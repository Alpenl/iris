"""Reconcile redacted imports offline. Produces plans and alerts, never runs jobs or posts replies."""

from collections import Counter, defaultdict
from datetime import date
import hashlib
import json
import re
import subprocess

if __package__:
    from .iris_handoff import git, label, repository, require
    from .run_evidence import COMMIT, DIGEST
else:
    from iris_handoff import git, label, repository, require
    from run_evidence import COMMIT, DIGEST


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def positive(value):
    return type(value) is int and value > 0


def observations(records, previous, now):
    """An omitted run stays charged. Only a pending observation can acquire a new outcome."""
    runs = previous.copy()
    require(isinstance(records, list), "missing run records")
    for row in records:
        require(set(row) == {"id", "target", "revision", "started", "finished", "status", "units", "cost",
                             "receipt_sha256"} and row["status"] in ("running", "unknown", "success", "failed")
                and positive(row["started"]) and row["started"] <= now and DIGEST.fullmatch(row["receipt_sha256"])
                and all(type(row[k]) is int and row[k] >= 0 for k in ("units", "cost")), "invalid run record")
        for k in ("id", "target", "revision"):
            require(label(row[k]) == row[k], "run references need canonical anonymous IDs")
        ended = row["finished"]
        if row["status"] in ("running", "unknown"):
            require(ended is None, "pending run already ended")
        else:
            require(positive(ended) and row["started"] <= ended <= now, "invalid run interval")
        prior = runs.get(row["id"])
        if prior and prior != row:
            require(prior["finished"] is None and (prior["status"] != "unknown" or ended is not None)
                    and all(prior[k] == row[k] for k in ("target", "revision", "started"))
                    and prior["units"] <= row["units"] and prior["cost"] <= row["cost"]
                    and prior["receipt_sha256"] != row["receipt_sha256"], "conflicting run identity or result")
        runs[row["id"]] = row
    return runs


def health(task, budget, runs, now):
    limits = {"concurrent", "seconds", "attempts", "units", "cost", "failures", "idle", "starts", "expires"}
    if not (isinstance(budget, dict) and budget.get("task") == task and type(budget.get("paused")) is bool
            and all(positive(budget.get(k)) for k in limits) and budget["starts"] <= now < budget["expires"]):
        return {"budget-missing"}, {}
    problems = {"manual-pause"} if budget["paused"] else set()
    current = [run for run in runs.values() if run["started"] >= budget["starts"] or not run["finished"]]
    active = [r for r in current if not r["finished"]]
    if len(active) >= budget["concurrent"]:
        problems.add("concurrency")
    if any((r["finished"] or now) - r["started"] >= budget["seconds"] for r in current):
        problems.add("timeout")
    if any(r["status"] == "unknown" for r in active):
        problems.add("unknown-result")
    attempts = Counter()
    failures, last, position = 0, None, None
    for run in sorted((r for r in runs.values() if r["finished"]), key=lambda r: (r["finished"], r["id"])):
        if run["status"] == "success" and run["finished"] - run["started"] < budget["seconds"]:
            failures, last, position = 0, run["finished"], run["id"]
        elif run["started"] >= budget["starts"]:
            failures += 1
            attempts[run["target"], run["revision"]] += 1
    if failures >= budget["failures"]:
        problems.add("failures")
    if any(n >= budget["attempts"] for n in attempts.values()):
        problems.add("attempts")
    if now - (last or budget["starts"]) >= budget["idle"]:
        problems.add("missed-watch")
    remaining = {k: budget[k] - sum(r[k] for r in current) for k in ("units", "cost")}
    for key, amount in remaining.items():
        if amount <= 0:
            problems.add(key + "-exhausted")
    return problems, dict(remaining=remaining, active=len(active), failures=failures, last_success=last,
                          last_run=position, elapsed=sum((r["finished"] or now) - r["started"] for r in current))


def feedback_event(repo, event):
    """Extract references only. No post body, command, URL or attachment survives the import."""
    issue, revision = event["issue"], event["revision"]
    require(positive(issue) and positive(revision) and event["action"] in ("opened", "comment", "edited", "reopened"),
            "invalid feedback identity")
    row = dict(issue=issue, revision=revision, action=event["action"])
    if (event["visibility"] != "public" or event["private_attachment"] is not False
            or any(post.get("visibility", "public") != "public" or post.get("private_attachment", False) is not False
                   for post in event["comments"])):
        return dict(row, private=True)
    require(event["scope"] in ("unknown", "host", "plugin", "shared") and isinstance(event["comments"], list)
            and event["area"] in ("player", "ui", "updater", "core", "plugin"), "invalid feedback category")
    prefix = r"https://github\.com/" + re.escape(repo)
    pattern = re.compile(prefix + r"/commit/([a-f0-9]{40}(?:[a-f0-9]{24})?)(?![a-f0-9])", re.I)
    pull = re.compile(prefix + r"/pull/([1-9][0-9]*)(?![0-9])", re.I)
    patches = {}
    for post in event["comments"]:
        body = post["body"]
        references = [sha.lower() for sha in pattern.findall(body)]
        references.extend(f"pr-{n}" for n in pull.findall(body))
        if re.search(r"(?m)^diff --git a/.+ b/.+$", body):
            references.append(hashlib.sha256(body.encode()).hexdigest())
        for ref in references:
            patches.setdefault(ref, label(post["actor"]))
    return dict(row, private=False, public_thread=event["channel"] == "issue", complete=event["complete"] is True,
                area=event["area"], scope=event["scope"], plugin=label(event["plugin"]) if event["plugin"] else None,
                patches=patches)


def import_feedback(repo, actor, data, control, state, problems):
    events, receipts = state["events"], state["receipts"]
    for event in (*data["events"], *data["backfill"]):
        if label(event["actor"]) == actor:
            continue
        row = feedback_event(repo, event)
        key = str(row["issue"])
        old = events.get(key)
        if old and old["revision"] >= row["revision"]:
            require(old["revision"] != row["revision"] or old == dict(row, action=old["action"]),
                    "conflicting event revision")
            continue
        events[key] = row
    for key, item in control["receipts"].items():
        require(key in events and set(item) == {"revision", "status", "reply", "receipt_sha256"}
                and positive(item["revision"]) and item["revision"] <= events[key]["revision"]
                and item["status"] in ("unknown", "sent", "not-sent") and DIGEST.fullmatch(item["receipt_sha256"])
                and (positive(item["reply"]) if item["status"] == "sent" else item["reply"] is None),
                "invalid thread receipt")
        prior = receipts.get(key)
        if prior:
            require(item["revision"] >= prior["revision"], "stale delivery receipt")
            if prior["reply"] is not None:
                # A timeout on an edit does not erase the original posted reply.
                require(item["reply"] in (None, prior["reply"]), "conflicting reply identity")
                item = dict(item, reply=prior["reply"])
        receipts[key] = item
    if any(item["status"] == "unknown" for item in receipts.values()):
        problems.add("unknown-result")


def verified(row):
    require(DIGEST.fullmatch(row["receipt_sha256"]), "missing independent evidence")
    return row


def feedback_plan(repo, actor, event, receipt, control, allowed, paused):
    key = str(event["issue"])
    plan = dict(issue=event["issue"], revision=event["revision"], thread=digest([repo, key]))
    if event["private"]:
        return dict(plan, mode="private-channel")
    route = repo
    if event["scope"] == "plugin":
        source = control["plugins"].get(event["plugin"])
        route = repository(verified(source)["repo"]) if source else None
    elif event["scope"] == "unknown":
        route = None
    patches = {}
    mentions = event["patches"].copy()
    pulls = control.get("pulls", {})
    for ref, item in pulls.items():
        require(re.fullmatch(r"pr-[1-9][0-9]*", ref) and COMMIT.fullmatch(item["revision"]) and positive(item["issue"]),
                "invalid existing patch source")
        if item["issue"] == event["issue"]:
            mentions.setdefault(ref, None)
    for ref, posted_by in mentions.items():
        source = pulls.get(ref) if ref.startswith("pr-") else control["sources"].get(ref)
        author = label(verified(source)["author"]) if source else None
        revision = source["revision"] if source and ref in pulls else ref
        previous = patches.get(revision, {})
        require(previous.get("author") in (None, author) or not author, "conflicting patch authors")
        patches[revision] = dict(reference=revision, posted_by=previous.get("posted_by") or posted_by,
                                 author=previous.get("author") or author)
    plan.update(route=route, label="area:" + event["area"], patches=list(patches.values()),
                template="acknowledge" if route else "request-redacted-reproduction")
    if release := control["releases"].get(key):
        version = verified(release)["version"]
        require(set(release) == {"version", "status", "revision", "receipt_sha256"}
                and release["status"] == "published" and COMMIT.fullmatch(release["revision"])
                and re.fullmatch(r"0\.0\.(?:0|[1-9][0-9]*)", version), "unverified published version")
        plan.update(template="verify-published-fix", version=version)
    elif duplicate := control["duplicates"].get(key):
        other = verified(duplicate)["issue"]
        require(positive(other) and other != event["issue"], "invalid duplicate reference")
        plan.update(template="confirmed-duplicate", duplicate=other)
    mode = "draft"
    if receipt and receipt["status"] == "unknown":
        mode = "lookup-receipt"
    elif not paused and event["public_thread"] and event["complete"] and (actor, "issue-" + key, "reply") in allowed:
        if receipt and receipt["reply"] is not None:
            plan["reply"] = receipt["reply"]
            mode = ("already-recorded" if receipt["status"] == "sent" and receipt["revision"] == event["revision"]
                    else "preview-update")
        else:
            mode = "preview-create"
    return dict(plan, mode=mode)


def retrospective(tree, data, previous, findings, allowed, problems):
    if __package__:
        from .iris_review import commit, diff
    else:
        from iris_review import commit, diff
    require(tree, "retrospective needs the named repository")
    base, head = commit(tree, data["base"]), commit(tree, data["head"])
    cursor = previous.get("cursor", base)
    require((cursor == base or head == cursor) and previous.get("pending_head") in (None, head)
            and git(tree, "merge-base", base, head).decode().strip() == base,
            "missing or changed audit range")
    commits = git(tree, "rev-list", "--reverse", "--topo-order", base + ".." + head).decode().splitlines()
    covered = data["covered"]
    require(commits and covered == commits[:len(covered)], "coverage skipped or reordered commits")
    if covered != commits:
        problems.add("retro-incomplete")
    severe = {"permission", "release", "data", "irreversible"}
    escalations = set()
    for row in data["findings"]:
        require(set(row) == {"root", "owner", "origin", "revision", "category", "date", "receipt_sha256"}
                and row["revision"] in covered and row["category"] in severe | {
                    "rework", "rollback", "missed-test", "misclassification", "missed-event", "cost", "duplicate-work"}
                and date.fromisoformat(row["date"]).isoformat() == row["date"], "invalid incident or audit range")
        origin = commit(tree, row["origin"])
        require(git(tree, "merge-base", origin, row["revision"]).decode().strip() == origin, "unknown root commit")
        label(row["owner"])
        key = digest([label(row["root"]), row["revision"], row["category"]])
        require(key not in findings or row == findings[key], "conflicting incident")
        if key not in findings and row["category"] in severe:
            escalations.add(label(row["root"]))
        findings[key] = verified(row)
    groups = defaultdict(list)
    for item in findings.values():
        groups[label(item["root"])].append(item)
    roots = []
    for root, items in sorted(groups.items()):
        origins = {item["origin"] for item in items}
        require(len(origins) == 1, "conflicting root commit")
        roots.append(dict(root=root, origin=origins.pop(), count=len(items),
                          owners=sorted({label(item["owner"]) for item in items}),
                          revisions=sorted({item["revision"] for item in items}),
                          escalate=any(item["category"] in severe for item in items), propose_test=len(items) > 1))

    def review(proposal):
        key = label(proposal["root"])
        reviewer = label(proposal["reviewer"])
        require(key in groups and reviewer != label(proposal["author"]) and (reviewer, "rules", "review") in allowed
                and DIGEST.fullmatch(proposal["review_sha256"]), "rule review requires an independent maintainer")
        bad, good = proposal["bad"], proposal["good"]
        samples = {row["revision"] for row in groups[key]}
        require(bad in samples and bad in covered and good in covered and bad != good, "invalid rule examples")

        def reasons(revision):
            parent = git(tree, "rev-parse", revision + "^1").strip().decode()
            return diff(tree, parent, revision)["reasons"]

        require(proposal["reason"] in reasons(bad) and not reasons(good), "counterexample or positive control failed")
        return dict(root=key, bad=bad, good=good, reproduced=True, reviewer=reviewer,
                    reason=proposal["reason"], review_sha256=proposal["review_sha256"])

    # A rejected proposal stops the cursor, but must not erase a valid incident.
    proposals = []
    batch = data.get("proposals")
    if not isinstance(batch, list):
        problems.add("rule-review")
        batch = []
    for proposal in batch:
        try:
            proposals.append(review(proposal))
        except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
            problems.add("rule-review")
            proposals.append(dict(reproduced=False, reason="rule-review"))
    return dict(roots=roots, proposals=proposals, cursor=cursor, rules_changed=False, escalations=sorted(escalations))


def replay(args, data, policy, allowed, history, entry, now):
    repo, actor, task = repository(args.repo), label(policy["actor"]), args.task
    rows = [r for r in history if r["kind"] == "replay" and r["repo"] == repo and r["task"] == task]
    previous = rows[-1] if rows else {}
    before = {name: {k: v for r in rows for k, v in r["delta"].get(name, {}).items()}
              for name in ("runs", "events", "receipts", "plans", "findings", "decisions")}
    state = {name: values.copy() for name, values in before.items()}
    for row in policy.get("decisions", []):
        require(set(row) == {"kind", "decided_by", "subject", "receipt_sha256"}
                and row["kind"] in ("invite", "departure", "suspension", "appeal")
                and label(row["subject"]) != label(row["decided_by"]), "unverified human decision")
        key = row["receipt_sha256"]
        require(key not in state["decisions"] or state["decisions"][key] == row, "conflicting human decision")
        state["decisions"][key] = verified(row)
    state["runs"] = observations(data["runs"], before["runs"], now)
    problems, usage = health(task, policy.get("budget"), state["runs"], now)
    if actor in map(label, policy["withdrawn"]) or previous.get("actor", actor) != actor:
        problems.add("identity")
    result = dict(usage=usage, moderation_actions=False)
    if task == "feedback":
        import_feedback(repo, actor, data, policy["feedback"], state, problems)
    elif task == "retro":
        result.update(retrospective(args.tree, data, previous, state["findings"], allowed, problems))
    # Bind resumption to the current evidence and limits, with a fresh identifier
    # for every pause. Old or copied recovery records cannot reopen a later stop.
    episode = previous.get("episode") or (digest([repo, task, entry["previous"]]) if problems else None)
    inputs = {k: v for k, v in state.items() if k != "plans"}
    controls = {k: v for k, v in policy.items() if k != "resume"}

    def fingerprint():
        return digest([repo, task, episode, inputs, controls, data.get("proposals"), data.get("covered")])

    checkpoint = fingerprint()
    if episode and not problems:
        approval = policy.get("resume")
        if (approval and label(approval["actor"]) != actor and approval["checkpoint_sha256"] == checkpoint
                and DIGEST.fullmatch(approval["replay_sha256"])
                and (label(approval["actor"]), task, "resume") in allowed):
            result["resumed_by"] = label(approval["actor"])
            entry["resumption"] = dict(actor=result["resumed_by"], checkpoint_sha256=checkpoint,
                                       replay_sha256=approval["replay_sha256"])
            episode = None
            checkpoint = fingerprint()
        else:
            problems.add("manual-resume")
    if task == "feedback":
        plans = []
        for key, event in state["events"].items():
            plan = feedback_plan(repo, actor, event, state["receipts"].get(key), policy["feedback"], allowed, bool(problems))
            if digest(plan) != before["plans"].get(key):
                plans.append(plan)
                state["plans"][key] = digest(plan)
        result["feedback"] = plans
    if task == "retro" and not problems:
        result["cursor"] = data["head"]
    delta = {name: {k: v for k, v in values.items() if v != before[name].get(k)} for name, values in state.items()}
    status = dict(actor=actor, episode=episode, checkpoint_sha256=checkpoint, cursor=result.get("cursor"),
                  pending_head=data["head"] if task == "retro" and problems else None,
                  budget_sha256=digest(policy.get("budget")), problems=sorted(problems))
    if any(delta.values()) or any(previous.get(k) != v for k, v in status.items()):
        entry.update(kind="replay", repo=repo, task=task, at=now, delta=delta, **status)
    result.update(checkpoint_sha256=checkpoint, blocked=bool(problems), problems=sorted(problems),
                  alerts=sorted(problems.difference(previous.get("problems", []), {"manual-resume"})))
    return result


def queue_health(args, record, policy, history, now):
    """Even a complete erratum cannot reuse a stopped, stale or different review run."""
    rows = [r for r in history if r["kind"] == "replay" and r["repo"] == repository(args.repo)
            and r["task"] == "review"]
    require(rows and not rows[-1]["problems"] and rows[-1]["actor"] == label(policy["review"]["queue_actor"])
            and rows[-1]["budget_sha256"] == digest(policy["budget"]), "review monitor unavailable or paused")
    runs = {k: v for row in rows for k, v in row["delta"]["runs"].items()}
    problems, _ = health("review", policy["budget"], runs, now)
    matches = [r for r in runs.values() if r["target"] == f"pr-{args.pr}" and r["started"] >= policy["budget"]["starts"]]
    require(not problems and matches and all(r["finished"] for r in matches),
            "check current review budget and receipts")
    last = max(matches, key=lambda r: r["started"])
    require(sum(r["started"] == last["started"] for r in matches) == 1
            and last["status"] == "success" and last["revision"] == args.integration
            and last["receipt_sha256"] == record["checks"]["sha256"],
            "retest changed or unconfirmed review target")
