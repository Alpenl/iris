"""Local coordination. No code from inspected Git objects or event payloads is executed."""

from contextlib import closing, contextmanager
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import stat
import subprocess
import tempfile
import time

if __package__:
    from . import iris_handoff as handoff
    from .iris_replay import digest, queue_health, replay
    from .run_evidence import DIGEST, parse_evidence_json
else:
    import iris_handoff as handoff
    from iris_replay import digest, queue_health, replay
    from run_evidence import DIGEST, parse_evidence_json


def external_path(path):
    """Keep the ledger and operator-owned inputs out of every checkout."""
    path = path.parent.resolve() / path.name
    handoff.require(not any(os.path.lexists(p / ".git") for p in path.parents), "expected a path outside Git")
    if os.path.lexists(path):
        info = path.lstat()
        handoff.require(stat.S_ISREG(info.st_mode) and not handoff._link(info) and info.st_nlink == 1,
                        "expected a private regular file")
    return path


def local_json(path):
    path = external_path(path)
    with path.open("rb") as stream:
        raw = stream.read(8 * 1024 * 1024 + 1)
    handoff.require(len(raw) <= 8 * 1024 * 1024, "oversized local record")
    return parse_evidence_json(raw.decode("utf-8")), hashlib.sha256(raw).hexdigest()


def grants(policy, repo, now):
    """Only the operator's out-of-tree controls participate. No event grants rights."""
    handoff.require(set(policy) <= {"repo", "actor", "grants", "withdrawn", "decisions", "feedback",
                                    "budget", "resume", "review"}
                    and handoff.repository(policy["repo"]) == repo and isinstance(policy["withdrawn"], list)
                    and isinstance(policy["grants"], list), "missing repository policy")
    withdrawn = set(map(handoff.label, policy["withdrawn"]))
    for decision in policy.get("decisions", []):
        if decision["kind"] in ("departure", "suspension"):
            handoff.require(handoff.label(decision["subject"]) in withdrawn, "withdraw obsolete grants first")
    active = set()
    for grant in policy["grants"]:
        actor, backup, sponsor = (handoff.label(grant[key]) for key in ("actor", "backup", "approved_by"))
        handoff.require(set(grant) == {"actor", "scope", "action", "starts", "expires", "approved_by",
                                       "backup", "receipt_sha256"}
                        and actor not in (sponsor, backup) and DIGEST.fullmatch(grant["receipt_sha256"])
                        and type(grant["starts"]) is int and type(grant["expires"]) is int
                        and grant["action"] in ("review", "queue", "reply", "resume"),
                        "invalid maintenance grant")
        if grant["starts"] <= now < grant["expires"] and actor not in withdrawn:
            active.add((actor, handoff.label(grant["scope"]), grant["action"]))
    return active


@contextmanager
def ledger(path, *, write, create=False):
    """Serialize compare-and-append across processes, including the first claim."""
    path = external_path(path)
    schema = "CREATE TABLE history (number INTEGER PRIMARY KEY, body TEXT NOT NULL, sha256 TEXT NOT NULL)"
    if create and not path.exists():
        path.parent.mkdir(mode=0o700, exist_ok=True)
        # Publish a complete, private database once. Never initialize an empty file
        # supplied by the caller or truncate a concurrent writer's first claim.
        with tempfile.TemporaryDirectory(dir=path.parent) as folder:
            fresh = Path(folder) / "ledger"
            fresh.touch(mode=0o600, exist_ok=False)
            with closing(sqlite3.connect(fresh)) as db, db:
                db.execute(schema)
            try:
                os.link(fresh, path)
            except FileExistsError:
                external_path(path)
    mode = "rw" if write else "ro"
    with closing(sqlite3.connect(f"{path.as_uri()}?mode={mode}", uri=True, timeout=10)) as db, db:
        db.execute("PRAGMA trusted_schema=OFF")
        db.execute("BEGIN IMMEDIATE" if write else "BEGIN")
        tables = list(db.execute("SELECT sql FROM sqlite_master"))
        handoff.require(tables == [(schema,)], "unrecognized local ledger")
        history = []
        previous = None
        for number, body, saved in db.execute("SELECT * FROM history ORDER BY number"):
            entry = parse_evidence_json(body)
            handoff.require(number == len(history) + 1 and entry["previous"] == previous
                            and digest(entry) == saved, "damaged local ledger")
            previous = saved
            history.append(entry)
        entry = {"previous": previous}
        yield history, entry
        if write and "kind" in entry:
            db.execute("INSERT INTO history (body, sha256) VALUES (?, ?)", (json.dumps(entry), digest(entry)))


def tree_state(root, base=None, files=()):
    tree = handoff.checkout(root, None)
    index_path = handoff.git(root, "rev-parse", "--path-format=absolute", "--git-path", "index")
    index = Path(os.fsdecode(index_path.rstrip(b"\n"))).resolve(strict=True)
    handoff.require(index.stat().st_nlink == 1, "shared index")
    clean = not (tree["working"] or tree["untracked"] or tree["staged"])
    base = base or tree["head"]
    handoff.require(handoff.git(root, "merge-base", base, tree["head"]).strip().decode() == base,
                    "base changed, recheck work")
    changed = handoff.git(root, "diff-tree", "-r", "--no-renames", "--no-commit-id", "--name-only",
                          "-z", base, tree["head"], "--")
    names = sorted(map(os.fsdecode, changed.split(b"\0")[:-1]))
    handoff.require(files is None or names == sorted(files), "committed file list mismatch")
    # A detached worktree has no shared branch. Its checkout and index still have to be unique.
    return dict(head=tree["head"], base=base, checkout=tree["checkout"], index_id=digest(os.path.normcase(index)),
                branch_id=digest(tree["branch"] if tree["branch"] != "HEAD" else tree["checkout"]),
                clean=clean, files=len(names), files_sha256=digest(names), input=handoff.validation_input(tree))


def record_claim(args, history, entry, now):
    key = f"{handoff.repository(args.repo)}#{args.issue}"
    handoff.require(args.issue > 0, "invalid issue number")
    history = [row for row in history if row["kind"] == "claim"]
    latest = {row["issue"]: row for row in history}
    prior = latest.get(key)
    if args.operation == "status":
        handoff.require(prior, "no local claim")
        return dict(current=prior, history=[row for row in history if row["issue"] == key],
                    check_due=prior["stage"] != "delivered" and now >= prior["next_check"])
    actor = handoff.label(args.actor)
    handoff.require(args.hours > 0, "invalid next check interval")
    next_check = now + 3600 * args.hours
    if args.operation == "claim":
        handoff.require((not prior and args.after is None)
                        or (prior and prior["stage"] == "delivered" and prior["generation"] == args.after),
                        "issue already claimed, check handoff records")
        state = tree_state(args.tree)
        handoff.require(state["clean"], "claim needs a clean, dedicated checkout")
        entry.update(stage="active", area=handoff.label(args.area), outstanding={}, resolved={},
                     generation=prior["generation"] + 1 if prior else 1)
    else:
        handoff.require(prior and prior["actor"] == actor and prior["stage"] != "delivered"
                        and prior["generation"] == args.generation, "stale claim or generation")
        handoff.require(DIGEST.fullmatch(args.receipt), "expected receipt digest")
        transfer = args.operation == "transfer"
        state = tree_state(args.tree, prior["base"], None if transfer else args.file)
        identity = ("checkout", "index_id", "branch_id")
        handoff.require(all(prior[k] == state[k] for k in identity), "wrong branch, index or checkout")
        handoff.require(handoff.git(args.tree, "merge-base", prior["head"], state["head"]).strip().decode()
                        == prior["head"], "previous checkpoint no longer reachable")
        entry.update(area=prior["area"], generation=prior["generation"] + 1, receipt=args.receipt)
        if transfer:
            handoff.require(prior["stage"] == "handoff" and not prior["outstanding"]
                            and state["input"] == prior["input"] and state["clean"], "handoff not ready")
            actor = handoff.label(args.to)
            target = tree_state(args.peer, prior["base"], None)
            handoff.require(actor != prior["actor"] and target["clean"] and target["head"] == prior["head"]
                            and all(target[k] != state[k] for k in identity), "handoff needs a separate clean checkout at the patch")
            state = target
            entry.update(stage="active", outstanding={}, resolved={})
        else:
            handoff.require(not {run for run, _ in args.pending}.intersection(run for run, _ in args.resolved),
                            "cannot observe and resolve the same run in one checkpoint")
            pending = handoff.outstanding(args.pending, prior["outstanding"], state["input"])
            resolved = {}
            for run, receipt in args.resolved:
                handoff.require(run in prior["outstanding"] and run in pending and DIGEST.fullmatch(receipt),
                                "unmatched validation receipt")
                old = prior["outstanding"][run]
                handoff.require(pending[run]["status"] != "identity-mismatch" and old["input"] == state["input"],
                                "validation identity or input mismatch")
                handoff.require(not old["started"] or handoff.process_start(old["pid"]) != old["started"],
                                "validation still running")
                resolved[run] = receipt
                del pending[run]
            if args.stage in ("delivered", "handoff"):
                handoff.require(state["clean"] and not pending, "resolve edits and validations before handoff")
            entry.update(stage=args.stage, outstanding=pending, resolved=resolved)
    for other, row in latest.items():
        if other != key and row["stage"] != "delivered":
            handoff.require(all(row[k] != state[k] for k in ("checkout", "branch_id", "index_id")),
                            "worktree, branch or index belongs to another issue")
    entry.update(state, kind="claim", issue=key, actor=actor, recorded=now, next_check=next_check)
    return dict(current=entry)


def run(parser, argv):
    commands = parser.add_subparsers(dest="operation", required=True)
    events = commands.add_parser("replay", allow_abbrev=False, help="Reconcile offline events, limits, alerts and recovery")
    events.add_argument("--task", choices=("feedback", "repair", "review", "registry", "retro", "release"), required=True)
    events.add_argument("--repo", required=True)
    events.add_argument("--ledger", type=Path, required=True, help="private SQLite file outside Git")
    events.add_argument("--policy", type=Path, required=True, help="operator-owned controls outside Git")
    events.add_argument("--record", type=Path, required=True, help="redacted observations outside Git")
    events.add_argument("--tree", type=Path, help="local Git repository for a retrospective")
    for action, help_text in (("preflight", "Read the actual Git diff without executing it"),
                              ("review", "Reconcile independent evidence against the actual integration tree")):
        inspect = commands.add_parser(action, allow_abbrev=False, help=help_text)
        inspect.add_argument("--tree", type=Path, required=True)
        inspect.add_argument("--base", required=True)
        inspect.add_argument("--head", required=True)
        inspect.add_argument("--integration", required=action == "review")
        inspect.add_argument("--queue", action="append", default=[], help="additional parent of a local queue simulation")
        if action == "review":
            inspect.add_argument("--repo", required=True)
            inspect.add_argument("--pr", type=int, required=True)
            inspect.add_argument("--branch", required=True)
            inspect.add_argument("--record", type=Path, required=True)
            inspect.add_argument("--policy", type=Path, required=True)
            inspect.add_argument("--ledger", type=Path, help="review monitor ledger required for queue preview")
    for action, help_text in (("claim", "Claim an issue in a clean dedicated tree"),
                              ("checkpoint", "Record work, tests and the exact committed file list"),
                              ("transfer", "Hand off a checkpoint to another checkout at the same commit"),
                              ("status", "Read the local handoff history for one issue")):
        op = commands.add_parser(action, allow_abbrev=False, help=help_text)
        op.add_argument("--ledger", type=Path, required=True, help="private SQLite file outside Git")
        op.add_argument("--repo", required=True, help="owner/repository")
        op.add_argument("--issue", type=int, required=True)
        if action == "status":
            continue
        op.add_argument("--actor", required=True, help="current holder ID")
        op.add_argument("--tree", type=Path, required=True)
        op.add_argument("--hours", type=int, default=24, help="hours until next check, never automatic reassignment")
        if action == "claim":
            op.add_argument("--area", required=True)
            op.add_argument("--after", type=int, help="explicitly reopen after this delivered generation")
            continue
        op.add_argument("--generation", type=int, required=True, help="last observed generation")
        op.add_argument("--receipt", required=True, help="SHA-256 of local progress or transfer record")
        if action == "transfer":
            op.add_argument("--to", required=True)
            op.add_argument("--peer", type=Path, required=True)
        else:
            op.add_argument("--stage", choices=("active", "waiting", "handoff", "delivered"), required=True)
            op.add_argument("--file", action="append", default=[], help="repeat for all changed paths since claim")
            op.add_argument("--pending", nargs=2, action="append", default=[], metavar=("RUN", "PID"))
            op.add_argument("--resolved", nargs=2, action="append", default=[], metavar=("RUN", "RECEIPT_SHA256"))
    args = parser.parse_args(argv)
    report = dict(external_actions=False, manual_review_required=True, blocked=True)
    try:
        if args.operation == "replay":
            with ledger(args.ledger, write=True, create=True) as (history, entry):
                data, _ = local_json(args.record)
                policy, _ = local_json(args.policy)
                now = int(time.time())
                allowed = grants(policy, handoff.repository(args.repo), now)
                report.update(replay(args, data, policy, allowed, history, entry, now))
        elif args.operation in ("preflight", "review"):
            if __package__:
                from .iris_review import preflight, review
            else:
                from iris_review import preflight, review
            preview = preflight(args)
            if args.operation == "review" and not preview["blocked"]:
                report.update(queue_preview=False)
                record, sha = local_json(args.record)
                policy, _ = local_json(args.policy)
                allowed = grants(policy, handoff.repository(args.repo), int(time.time()))
                handoff.require(policy["review"]["record_sha256"] == sha, "record changed after review")
                checked = review(args, preview, record, policy["review"], allowed)
                if checked["queue_preview"]:
                    handoff.require(args.ledger, "queue preview needs local review monitoring records")
                    with ledger(args.ledger, write=False) as (history, _):
                        queue_health(args, record, policy, history, int(time.time()))
                preview.update(checked)
            report.update(preview)
        else:
            with ledger(args.ledger, write=args.operation != "status", create=args.operation == "claim") as (history, entry):
                result = record_claim(args, history, entry, int(time.time()))
            report.update(result, blocked=False)
    except handoff.InspectionError as exc:
        report["reason"] = str(exc)
    except (OSError, sqlite3.Error, subprocess.SubprocessError, ValueError, AttributeError, KeyError,
            TypeError, OverflowError, RecursionError):
        report["reason"] = "cannot verify local records, checkout or identity"
    print(json.dumps(report, sort_keys=True, indent=2))
    return int(report["blocked"])
