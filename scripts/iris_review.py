"""Static preflight and independent review of explicitly named, local Git objects."""

import hashlib
from pathlib import Path
import re
import tomllib

if __package__:
    from ._script_loader import load_script
    from .iris_handoff import git, label, repository, require
    from .run_evidence import COMMIT, DIGEST
else:
    from _script_loader import load_script
    from iris_handoff import git, label, repository, require
    from run_evidence import COMMIT, DIGEST


HERE = Path(__file__).resolve().parent
# Use the rules from the operator's checkout. Never import a candidate script.
CHANGES = load_script("ci-changes.py")
SUMMARY = load_script("ci-summary.py")
MEMBERS = set(tomllib.loads((HERE.parent / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["members"])
SOURCE = re.compile(r"(crates/(iris-[a-z-]+)|apps/desktop)/(?:src|tests)/[a-zA-Z0-9_/-]+\.rs")
RULES = re.compile(r"(?i)(?:^|/)(?:\.agents|fixtures|goldens?|baseline|records|decisions|"
                   r"AGENTS\.md|ACCEPTANCE\.md|TASKS\.md|GOVERNANCE\.md|COMMUNITY\.md|"
                   r"HARNESS\.md|AUTOMATION\.md|SECURITY\.md|CODE_OF_CONDUCT\.md)(?:/|$)")
# These are reasons to ask a specialist, never a proof that other source is safe.
SENSITIVE = re.compile(r"(?ix)\b(?:unsafe|extern|pub|include(?:_str|_bytes)?|env|option_env|"
                       r"command|process|fs|net|socket|TcpStream|UdpSocket|reqwest|curl|"
                       r"token|secret|password|credentials?|permissions?|grant|authorize|migration)\b|"
                       r"https?://|\#\s*\[\s*(?:link|path|ignore|allow|expect)")
LIMIT = 8 * 1024 * 1024


def commit(root, sha):
    require(isinstance(sha, str) and COMMIT.fullmatch(sha)
            and git(root, "rev-parse", "--verify", sha + "^{commit}").strip().decode() == sha,
            "expected an exact local commit")
    return sha


def changed_lines(old, new):
    before, after = old.splitlines(keepends=True), new.splitlines(keepends=True)
    start = 0
    while start < min(len(before), len(after)) and before[start] == after[start]:
        start += 1
    while min(len(before), len(after)) > start and before[-1] == after[-1]:
        before.pop()
        after.pop()
    return before[:start], before[start:], after[start:]


def erratum(root, base, head, prefix, before, after):
    """Narrow preview only. An independent review and a digest-bound grant are still required."""
    if len(before) != 1 or len(after) != 1 or any(line.lstrip().startswith(("```", "~~~")) for line in prefix):
        return False
    original, revised = before[0], after[0]
    if all(re.fullmatch(r"[a-zA-Z][a-zA-Z ,.]{10,200}\n", text) for text in (original, revised)):
        left, right = (re.split(r"([a-zA-Z]+)", text) for text in (original, revised))
        changes = [(a, b) for a, b in zip(left, right) if a != b]
        if len(left) != len(right) or len(changes) != 1:
            return False
        a, b = changes[0]
        if not (a.isalpha() and b.isalpha() and min(len(a), len(b)) >= 5):
            return False
        first = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
        return (a[first + 1:] == b[first + 1:] if len(a) == len(b)
                else a[first + 1:] == b[first:] or b[first + 1:] == a[first:])
    link = re.compile(r"([a-zA-Z ,.]*\[[a-zA-Z ]+\]\()(docs/[A-Za-z0-9_/-]+\.md)(\)[a-zA-Z ,.]*\n)")
    left, right = link.fullmatch(original), link.fullmatch(revised)
    if not left or not right or (left[1], left[3]) != (right[1], right[3]):
        return False
    return (not git(root, "ls-tree", "-z", base, "--", left[2])
            and git(root, "ls-tree", "-z", head, "--", right[2]).startswith(b"100644 blob "))


def reasons_for(root, base, head, path, old, new):
    if RULES.search(path):
        return {"rules-or-evidence"}
    if path.startswith((".github/", "scripts/", ".cargo/")) or path.endswith(("build.rs", ".sh", ".ps1")):
        return {"automation"}
    if path.endswith((".toml", ".lock", "package.json", "package-lock.json")):
        return {"dependencies"}
    if path.startswith(("contracts/", "sdk/", "crates/iris-api/", "crates/iris-plugin-sdk/")):
        return {"public-contract"}
    if path.endswith(".md"):
        if path in ("README.md", "README.zh-CN.md") and erratum(root, base, head, *changed_lines(old, new)):
            return set()
        return {"documentation"}
    if (source := SOURCE.fullmatch(path)) and source[1] in MEMBERS:
        _, before, after = changed_lines(old, new)
        if SENSITIVE.search("".join(before + after)) or path.startswith(("crates/iris-updater/", "crates/iris-data/")):
            return {"sensitive-source"}
        return set()
    return {"unclassified"}


def diff(root, base, head):
    # Both sides of every rename count. Read the blob bytes without textconv,
    # an external diff driver, filters, checkouts or working-tree attributes.
    raw = git(root, "diff-tree", "-r", "--raw", "--no-renames", "--no-abbrev", "--no-ext-diff",
              "--no-textconv", "--no-commit-id", "-z", base, head, "--")
    fields = raw.split(b"\0")
    require(fields.pop() == b"" and fields and len(fields) % 2 == 0, "empty or invalid Git comparison")
    rows, paths, scopes, reasons = [], [], set(), set()
    remaining = LIMIT
    for meta, name in zip(fields[::2], fields[1::2], strict=True):
        left, right, old_oid, new_oid, action = meta.decode("ascii").removeprefix(":").split()
        require(action in ("M", "A", "D", "T") and COMMIT.fullmatch(old_oid) and COMMIT.fullmatch(new_oid),
                "invalid Git object change")
        path = name.decode("utf-8")
        paths.append(path)
        source = SOURCE.fullmatch(path)
        scope = ((source[2] or "desktop") if source and source[1] in MEMBERS
                 else "docs" if path.endswith(".md") else "repository")
        scopes.add(scope)
        signals = set()
        if not {left, right} <= {"000000", "100644"}:
            signals.add("mode-or-link")
        elif len(fields) > 1024:
            signals.add("large-change")
        else:
            bodies = []
            for mode, oid in ((left, old_oid), (right, new_oid)):
                if mode == "000000":
                    bodies.append("")
                    continue
                size = int(git(root, "cat-file", "-s", oid))
                remaining -= size
                if remaining < 0:
                    signals.add("large-change")
                    break
                content = git(root, "cat-file", "blob", oid)
                require(len(content) == size, "truncated Git object")
                try:
                    bodies.append(content.decode("utf-8"))
                except UnicodeError:
                    signals.add("binary")
                    break
                if b"\0" in content:
                    signals.add("binary")
                    break
            if not signals:
                signals.update(reasons_for(root, base, head, path, *bodies))
        reasons.update(signals)
        rows.append(dict(path_sha256=hashlib.sha256(name).hexdigest(), action=action, scope=scope,
                         reasons=sorted(signals)))
    return dict(change_sha256=hashlib.sha256(raw).hexdigest(), paths=paths, files=rows,
                scopes=sorted(scopes), reasons=sorted(reasons))


def preflight(args):
    root = args.tree.resolve(strict=True)
    base, head = (commit(root, value) for value in (args.base, args.head))
    common = git(root, "merge-base", "--all", base, head).decode().splitlines()
    require(len(common) == 1, "ambiguous merge base")
    current = diff(root, common[0], head)
    queue = [commit(root, item) for item in args.queue]
    require(len({base, head, *queue}) == len(queue) + 2 and (not queue or args.integration),
            "ambiguous queue inputs")
    reasons = set(current["reasons"])
    scopes = set(current["scopes"])
    all_paths = set(current["paths"])
    integrated = current
    if args.integration:
        integration = commit(root, args.integration)
        parents = git(root, "rev-list", "--parents", "-1", integration).decode().split()
        require(parents == [integration, base, head, *queue], "integration parents changed, retest")
        integrated = diff(root, base, integration)
        reasons.update(integrated["reasons"])
        scopes.update(integrated["scopes"])
        all_paths.update(integrated["paths"])
        if current["change_sha256"] != integrated["change_sha256"]:
            reasons.add("integration-drift")
    official = CHANGES["official_crates"]((HERE / "build-official-plugins.py").read_bytes())
    plan = CHANGES["classify"](integrated["paths"], official)
    selected = ("rebuild" if queue or plan.official_plugins_changed else "docs" if plan.docs_only
                else "scripts" if plan.scripts_only else "platforms")
    risk = ("special" if reasons else "erratum-candidate" if scopes == {"docs"} else "ordinary")
    return dict(base=base, head=head, integration=args.integration, queue=queue, common=common[0],
                change_sha256=current["change_sha256"], integration_sha256=integrated["change_sha256"],
                files=current["files"], integration_files=integrated["files"] if "integration-drift" in reasons else [],
                scopes=sorted(scopes), reasons=sorted(reasons), risk=risk, plan=selected,
                needs_ui=any(p.startswith("apps/desktop/src/") for p in all_paths),
                next="owner-before-execution" if reasons else "isolated-validation", blocked=bool(reasons))


def check_ci(checks, preview):
    event = "merge_group" if preview["queue"] else "pull_request"
    require(checks["event"] == event and checks["revision"] == preview["integration"]
            and checks["documentation"] == "success" and DIGEST.fullmatch(checks["sha256"])
            and all(type(checks[k]) is int and checks[k] > 0 for k in ("run", "attempt")),
            "incomplete or stale CI snapshot")
    needs = checks["needs"]
    flags = needs["changes"]["outputs"]
    for key, plan in (("docs_only", "docs"), ("scripts_only", "scripts"), ("official_plugins_changed", "rebuild")):
        require(flags.get(key) == str(preview["plan"] == plan).lower(), "CI selection differs from actual change")
    require(not SUMMARY["summarize"](event, needs)[1], "missing or unsuccessful Checks jobs")


def check_regression(rows, preview):
    """Only a matched behavior assertion qualifies, not an arbitrary nonzero exit."""
    require(isinstance(rows, dict) and isinstance(rows["adjacent"], list) and rows["adjacent"],
            "missing reproduction or adjacent checks")
    seen = set()
    for name, trial in (("base", rows["old"]), ("head", rows["fixed"]), ("integration", rows["integrated"]),
                        *(("integration", t) for t in rows["adjacent"])):
        old = name == "base"
        require(trial["revision"] == preview[name] and trial["status"] == ("assertion-failed" if old else "passed")
                and type(trial["matched"]) is int and trial["matched"] > 0
                and type(trial["exit_code"]) is int and (trial["exit_code"] > 0 if old else trial["exit_code"] == 0)
                and all(DIGEST.fullmatch(trial[k]) for k in ("input_sha256", "expectation_sha256",
                                                               "command_sha256", "sha256"))
                and trial["sha256"] not in seen, "invalid behavior failure or retest")
        seen.add(trial["sha256"])
        label(trial["case"])
        label(trial["platform"])
    for trial in (rows["fixed"], rows["integrated"]):
        require(all(trial[k] == rows["old"][k] for k in ("case", "platform", "input_sha256",
                                                          "expectation_sha256", "command_sha256")),
                "changed reproduction, command or expectation")
    require(all(t["case"] != rows["old"]["case"] for t in rows["adjacent"]), "missing distinct adjacent test")


def check_visual(visual, golden):
    platforms = {"windows", "macos", "linux-wayland", "linux-x11"}
    require(isinstance(visual, dict) and isinstance(golden, dict) and set(visual) == set(golden) == platforms,
            "missing desktop comparison")
    for platform, pair in visual.items():
        for phase in ("before", "after"):
            capture = pair[phase]
            require(set(capture) == {"screen", "layout", "keyboard", "focus", "reader"}
                    and all(DIGEST.fullmatch(value) for value in capture.values()), "missing visual evidence")
        require(pair["after"] == golden[platform], "product owner decision required for changed behavior or reference")


def attribution(root, source, record, preview, authors):
    patch = record["patch"]
    if source is None:
        require(patch is None, "unconfirmed patch origin")
        return None
    require(patch and source == {"revision": patch["revision"], "author": patch["author"]}
            and label(source["author"]) in authors and DIGEST.fullmatch(patch["replay_sha256"]),
            "replay the existing patch and preserve its author")
    original = commit(root, source["revision"])
    ancestor = git(root, "merge-base", original, preview["head"]).decode().strip()
    require(git(root, "merge-base", original, preview["common"]).decode().strip() != original,
            "existing patch already in the baseline")
    if patch["mode"] == "adopted":
        require(ancestor == original, "adopted patch missing from history")
    else:
        require(patch["mode"] == "rewritten" and ancestor not in (original, preview["head"])
                and len(authors) > 1, "rewritten patch needs distinct original and modifier")
    return dict(mode=patch["mode"], original=original, author=label(source["author"]), contributors=sorted(authors),
                replay_sha256=patch["replay_sha256"])


def review(args, preview, record, policy, allowed):
    target = dict(repo=repository(args.repo), branch=args.branch, pr=args.pr, base=args.base, head=args.head,
                  integration=args.integration, queue=args.queue)
    require(set(record) == {"target", "change_sha256", "draft", "unresolved", "gaps", "performed_by", "authors",
                            "patch", "regression", "reviews", "visual", "checks"}
            and set(policy) == {"target", "erratum_sha256", "source", "queue_actor", "golden", "record_sha256"}
            and args.pr > 0 and args.branch and record["target"] == policy["target"] == target
            and record["change_sha256"] == preview["change_sha256"], "stale target, patch or review")
    require(record["draft"] is False and type(record["unresolved"]) is int and record["unresolved"] == 0
            and record["gaps"] == [], "draft, unresolved review or verification gap")
    require(isinstance(record["authors"], list) and record["authors"], "missing attribution")
    authors = set(map(label, record["authors"]))
    executor = label(record["performed_by"])
    covered = set()
    for row in record["reviews"]:
        actor, scope = label(row["actor"]), label(row["scope"])
        require(set(row) == {"actor", "scope", "sha256"}
                and actor not in authors and actor != executor and DIGEST.fullmatch(row["sha256"])
                and (actor, scope, "review") in allowed and scope not in covered,
                "self-review, duplicate, unscoped or expired reviewer")
        covered.add(scope)
    require(covered == set(preview["scopes"]), "unreviewed change scope")
    check_ci(record["checks"], preview)
    origin = attribution(args.tree, policy["source"], record, preview, authors)
    if preview["risk"] == "ordinary" or record["regression"] is not None:
        check_regression(record["regression"], preview)
    if preview["needs_ui"] or record["visual"] is not None or policy["golden"] is not None:
        check_visual(record["visual"], policy["golden"])
    queue = preview["risk"] == "erratum-candidate"
    if queue:
        require(policy["erratum_sha256"] == preview["change_sha256"]
                and (label(policy["queue_actor"]), f"pr-{args.pr}", "queue") in allowed,
                "missing exact erratum or queue grant")
    return dict(queue_preview=queue, next="recheck-before-queue" if queue else "module-maintainer",
                attribution=origin, authors=sorted(authors), executor=executor, ci_run=record["checks"]["run"],
                attempt=record["checks"]["attempt"])
