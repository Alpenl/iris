"""Read Iris Next registers for the CLI and the offline documentation checks."""
from collections import Counter, defaultdict
from datetime import date
from graphlib import CycleError, TopologicalSorter
from hashlib import sha256
import json
from pathlib import Path
import re
import sys

if __package__:
    from .docs_baseline import check_baseline
    from .run_evidence import COMMIT, DIGEST, parse_evidence_json
else:
    from docs_baseline import check_baseline
    from run_evidence import COMMIT, DIGEST, parse_evidence_json


TASK = r"M\d+-\d+[a-z]+"
FEATURE = r"F\d{2,}"
# Decisions 0003–0005. Adding a group or changing a classification must not silently
# remove a desktop commitment from the release gate.
INDEPENDENT = {
    *(f"M0-5{letter}" for letter in "abcdefghi"),
    "M2-1i", "M3-2i", "M3-2k", "M3-2l", "M3-3b", "M3-3d", "M3-3e",
    "M4-1b", "M4-1c", "M4-1d", "M4-1e", "M4-2c", "M4-2d", "M4-2e",
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def acceptance_floor():
    """Independent commitments from the last reviewed revision and decision 0005."""
    path = Path(__file__).with_name("fixtures") / "iris-next-acceptance.json"
    return parse_evidence_json(path.read_text(encoding="utf-8"))


def check_minimums(records, assignments):
    floor = acceptance_floor()
    expected = [(key, scope) for scope, keys in floor["scopes"].items() for key in keys]
    require(len(expected) == len(records) and dict(expected).keys() == records.keys(),
            "ACCEPTANCE missing or duplicate task in scope baseline")
    for key, scope in expected:
        require(records[key]["scope"] == scope, f"ACCEPTANCE changed scope: {key} needs {scope}")
    require(floor["features"].keys() == assignments.keys(), "FEATURES coverage baseline differs")
    for feature, keys in floor["features"].items():
        require(keys and assignments[feature] == keys[0]
                and set(keys) <= records.keys()
                and all(feature in records[k]["features"] for k in keys), f"FEATURES wrong coverage: {feature}")
    # A prerequisite may be indirect. Do not require redundant direct edges.
    ancestors = {}
    graph = {k: row["requires"] for k, row in records.items()}
    for k in TopologicalSorter(graph).static_order():
        ancestors[k] = set(graph[k]).union(*(ancestors[p] for p in graph[k]))
    for key, parents in floor["requires"].items():
        missing = set(parents) - ancestors.get(key, set())
        require(not missing, f"TASKS missing prerequisite: {key} {sorted(missing)}")
    for k, row in records.items():
        row["affected_tasks"] = sorted(other for other, upstream in ancestors.items() if k in upstream)


def signed_off(key, result):
    """Evidence text is not part of the status. Explanations live in linked records."""
    status, _, evidence = result.partition(" ")
    closed = status == "通过"
    require(closed or status in {"待验", "失败", "缺少环境", "部分通过"},
            f"ACCEPTANCE invalid status: {key}")
    if closed:
        require(evidence.strip(), f"ACCEPTANCE missing evidence: {key}")
    if evidence:
        require(re.fullmatch(r"(?:\s*\[\S[^\]\n]*\]\((?!#\))[^\s()]+\))+", evidence),
                f"ACCEPTANCE malformed evidence: {key}")
    return closed


def dependency_graph(tasks, keys):
    """Expand group rules and per-task additions, including the desktop release gate."""
    members = defaultdict(set)
    for key in keys:
        members[re.sub("[a-z]+$", "", key)].add(key)
    graph = {key: set() for key in keys}
    independent, seen = set(), set()
    header = "| 工作组或任务 | 开工依赖 | 独立启用 |"
    require(tasks.count(header) == 1, "TASKS missing or duplicate dependency table")
    table = tasks.split(header)[1].strip().split("\n\n")[0].splitlines()
    require(table[0] == "| --- | --- | --- |", "TASKS malformed dependency table")
    for row in table[1:]:
        fields = [cell.strip() for cell in row.strip("|").split("|")]
        require(len(fields) == 3 and all(fields), f"TASKS malformed dependency: {row}")
        owner, needs, optional = fields
        require(owner in keys or owner in members, f"TASKS unknown owner: {owner}")
        require(owner not in seen, f"TASKS duplicate rule: {owner}")
        seen.add(owner)
        if optional != "—":
            require(owner in members and owner != "M5-2", f"TASKS invalid scope: {owner}")
            subset = members[owner] if optional == "全组" else set(optional.split())
            require(subset <= members[owner], f"TASKS wrong scope: {owner}")
            independent.update(subset)
        if owner == "M5-2":
            require(needs == "桌面联验", "TASKS missing desktop gate")
            continue
        deps = set() if needs == "—" else set(needs.split())
        require(deps <= keys, f"TASKS unknown dependency: {owner} {sorted(deps - keys)}")
        for key in members.get(owner, {owner}):
            graph[key].update(deps)
    require(members.keys() <= seen, f"TASKS missing group rules: {sorted(members.keys() - seen)}")
    require(independent == INDEPENDENT,
            f"TASKS changed independent scope: {sorted(independent ^ INDEPENDENT)}")
    require({"M5-2a", "M5-2b", "M5-2c"} <= keys, "TASKS incomplete release sequence")
    require("M5-2a" in graph["M5-2b"] and "M5-2b" in graph["M5-2c"],
            "TASKS missing release order")
    require("M3-1g" in graph.get("M3-2j", ()) and "M3-2j" in graph.get("M3-2h", ()),
            "TASKS SDK freeze requires the verified toolchain and independent plugin challenge")
    desktop = keys - independent
    for key in members["M5-2"]:
        graph[key].update(desktop - members["M5-2"])
    for key in desktop:
        require(not graph[key] & independent,
                f"TASKS desktop depends on independent work: {key} {sorted(graph[key] & independent)}")
    try:
        order = list(TopologicalSorter(graph).static_order())
    except CycleError as exc:
        raise ValueError("TASKS cycle: " + " -> ".join(exc.args[1])) from exc
    # An unavailable legacy package blocks the cutover, not the first native window.
    waiting_for_packages = {"M0-1c"}
    for key in order:
        if graph[key] & waiting_for_packages:
            require(not key.startswith(("M0-3", "M1-")), f"TASKS early desktop waits for packages: {key}")
            waiting_for_packages.add(key)
    return graph, independent


def check_scenarios(page, desktop):
    """Each architecture scenario reuses desktop evidence before the final review."""
    required = acceptance_floor()["scenarios"]
    expected = {f"V{i:02}" for i in range(1, 11)}
    require(required.keys() == expected, "Missing scenario baseline")
    for row in page.splitlines():
        if not row.startswith("| V"):
            continue
        cells = [cell.strip() for cell in row.strip("|").split("|")]
        key = cells[0]
        require(len(cells) == 5 and all(cells) and key in expected, f"Invalid or duplicate scenario: {key}")
        expected.remove(key)
        observed = set()
        for link in cells[-1].split():
            match = re.fullmatch(r"\[(" + TASK + r")\]\(ACCEPTANCE\.md#([^)]+)\)", link)
            require(match and match[1] in desktop and not match[1].startswith("M5-2")
                    and match[1].lower() == match[2], f"Invalid scenario evidence: {key} {link}")
            require(match[1] not in observed, f"Duplicate scenario evidence: {key}")
            observed.add(match[1])
        require(set(required[key]) <= observed, f"Missing scenario evidence: {key}")
    require(not expected, f"Missing architecture scenarios: {sorted(expected)}")


def read_registers(features, tasks, acceptance):
    """Parse and cross-check the three registers once, including completed work."""
    records = {}
    check_baseline(features)
    reviews = defaultdict(set)

    assignments, checklist, results, counts = {}, {}, {}, {}
    for row in features.splitlines():
        if not row.startswith("| F"):
            continue
        cells = [x.strip() for x in row.strip("|").split("|")]
        key = cells[0]
        require(len(cells) == 6 and re.fullmatch(FEATURE, key), f"FEATURES malformed: {key}")
        links = re.findall(r"\[(" + TASK + r")\]\(TASKS\.md#([^)]+)\)", cells[3])
        require(links and all(name.lower() == ref for name, ref in links)
                and len(set(links)) == len(links) and links[0][0].split("-")[0] == cells[2]
                and f'id="{key.lower()}"' in cells[3], f"FEATURES wrong task: {key}")
        require(key not in assignments, f"FEATURES duplicate: {key}")
        assignments[key] = links[0][0]
        for name, _ in links[1:]:
            reviews[name].add(key)
    require({f"F{i:02}" for i in range(1, 46)} <= assignments.keys(), "FEATURES missing baseline ID")

    group = stage = None
    for row in tasks.splitlines():
        if match := re.match(r"^\| \[(M\d+)\].*?\|[^|]*\|\s*(\d+)\s*\|", row):
            require(match[1] not in counts, f"TASKS duplicate stage: {match[1]}")
            counts[match[1]] = int(match[2])
        if row.startswith("## M"):
            stage, group = row[3:], None
        if re.match(r"^### M\d+-\d+ ", row):
            group = row.split()[1]
            require(group.split("-")[0] == stage, f"TASKS wrong stage: {group}")
        if not row.startswith("- ["):
            continue
        match = re.match(r'^- \[([ x])\] <a id="([^"]+)"></a>\*\*(' + TASK + r")\*\* (.+)", row)
        require(match, f"TASKS malformed: {row[:60]}")
        state, anchor, key, body = match.groups()
        require(key not in checklist, f"TASKS duplicate: {key}")
        require(re.sub("[a-z]+$", "", key) == group and anchor == key.lower()
                and f"](ACCEPTANCE.md#{anchor})" in body, f"TASKS wrong reference: {key}")
        covered = re.findall(FEATURE, body.partition("）")[0]) if body.startswith("（") else []
        require(sorted(covered) == sorted(f for f, t in assignments.items() if t == key),
                f"TASKS wrong coverage: {key}")
        checklist[key] = (state == "x", covered)
        records[key] = {"id": key, "summary": body.split(" [验收](")[0]}
    actual = Counter(t.split("-")[0] for t in checklist)
    require(actual and dict(actual) == counts, f"TASKS stage totals {counts} != {dict(actual)}")
    require(set(assignments.values()) | reviews.keys() <= checklist.keys(), "FEATURES unknown task")
    graph, independent = dependency_graph(tasks, set(checklist))
    summary = re.search(r"(\d+) 个阶段、(\d+) 组工作、(\d+) 项", tasks)
    require(summary and tuple(map(int, summary.groups())) == (
        len(actual), len({re.sub("[a-z]+$", "", t) for t in checklist}), len(checklist)
    ), "TASKS incorrect summary")

    stage = None
    for row in acceptance.splitlines():
        if row.startswith("## M"):
            stage = row[3:]
        if not re.match(r"^\|\s*(?:<a |M\d)", row):
            continue
        cells = [x.strip() for x in row.strip("|").split("|")]
        require(len(cells) == 6 and all(cells), f"ACCEPTANCE malformed: {cells[0]}")
        match = re.fullmatch(r'<a id="([^"]+)"></a>(' + TASK + r")", cells[0])
        require(match and match[1] == match[2].lower(), f"ACCEPTANCE malformed ID: {cells[0]}")
        key = match[2]
        require(key in checklist and key not in results and key.split("-")[0] == stage,
                f"ACCEPTANCE unknown, misplaced or duplicate: {key}")
        done, covered = checklist[key]
        labels = covered + (["复验", *sorted(reviews[key])] if reviews[key] else [])
        require(cells[1] == (" ".join(labels) or "—"), f"ACCEPTANCE wrong coverage: {key}")
        closed = signed_off(key, cells[-1])
        links = re.findall(r"\]\(([^\s()]+)\)", cells[-1])
        if closed:
            require(links and re.fullmatch(rf"records/{key}/[0-9a-f]{{64}}\.json", links[0]),
                    f"ACCEPTANCE first evidence must be a task-specific receipt: {key}")
        require(closed == done, f"ACCEPTANCE status differs from TASKS: {key}")
        require(cells[4] in CHECKS, f"ACCEPTANCE unknown scope: {key}")
        records[key].update(
            features=sorted(covered + list(reviews[key])), first=covered, requires=sorted(graph[key]),
            independent=key in independent, action=cells[2], expected=cells[3], scope=cells[4],
            status=cells[-1].split()[0], evidence_links=links, required_checks=["local", "ci", *CHECKS[cells[4]]],
        )
        results[key] = closed
    require(checklist.keys() == results.keys(), f"ACCEPTANCE missing: {sorted(checklist.keys() - results.keys())}")
    check_minimums(records, assignments)
    complete = {key for key, done in results.items() if done}
    for key in complete:
        require(graph[key] <= complete, f"ACCEPTANCE unmet prerequisites: {key} {sorted(graph[key] - complete)}")
    pending = {feature: {first} - complete for feature, first in assignments.items()}
    for key, features_here in reviews.items():
        if key not in complete:
            for feature in features_here:
                pending[feature].add(key)
    for key, record in records.items():
        record["blocked_by"] = sorted(graph[key] - complete)
    return pending, records


# Minimum evidence categories. Per-device, package and scenario detail is reviewed
# in the referenced artifacts, never inferred from a successful command.
DESKTOP = ("windows", "macos", "linux-wayland", "linux-x11")
CHECKS = {
    "通用": (), "旧端": ("windows", "macos"), "桌面": DESKTOP,
    "包": ("package",), "联机": ("service",), "发行": (*DESKTOP, "release"),
}
CHALLENGE_INPUTS = {"host", "sdk", "webdav", "author_tools", "public_reference"}
RELEASE_FILES = {"windows-x64-installer", "windows-x64-zip", "linux-x64-appimage",
                 "macos-arm64-dmg", "macos-arm64-zip", "macos-x64-dmg", "macos-x64-zip"}


def check_approvals(root, records):
    """Inspect archived public summaries, without borrowing the current HEAD as their tested revision."""
    approved = {}
    for key, row in records.items():
        if row["status"] != "通过":
            continue
        links = row["evidence_links"]
        require(links and re.fullmatch(rf"records/{key}/[0-9a-f]{{64}}\.json", links[0]),
                f"ACCEPTANCE wrong receipt path: {key}")
        rel = links[0]
        path = root / "docs" / rel
        require(path.resolve() == root.resolve() / "docs" / rel and path.is_file(),
                f"ACCEPTANCE missing or redirected record: {key}")
        raw = path.read_bytes()
        require(sha256(raw).hexdigest() == path.stem, f"ACCEPTANCE altered receipt: {key}")
        record = parse_evidence_json(raw.decode("utf-8"))
        require(isinstance(record, dict) and record.get("scope") == row["scope"],
                f"ACCEPTANCE receipt scope mismatch: {key}")
        base, revision = record.get("base"), record.get("revision")
        require(all(isinstance(v, str) and COMMIT.fullmatch(v) for v in (base, revision)),
                f"ACCEPTANCE missing revision: {key}")
        verify_evidence({"query": key, "revision": revision, "dirty": False, "tasks": [row]}, record, base)
        fields = {"schema", "task", "base", "revision", "dirty", "scope", "checks", "artifact_sha256",
                  "run_id", "review_id", "performed_by", "reviewed_by", "reviewed_on"}
        if key == "M3-2j":
            fields.add("inputs")
        if key in {"M5-2b", "M5-2c"}:
            fields.add("packages")
        require(record.keys() <= fields and all(
                c.keys() == {"id", "status", "matched", "sha256"}
                and re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9._-]{0,95}", c["id"]) for c in record["checks"]),
                f"ACCEPTANCE unexpected public receipt content: {key}")
        for field in ("run_id", "review_id", "performed_by", "reviewed_by"):
            value = record.get(field)
            require(isinstance(value, str) and re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9._-]{0,95}", value),
                    f"ACCEPTANCE missing public reference: {key} {field}")
        require(record["performed_by"].casefold() != record["reviewed_by"].casefold(),
                f"ACCEPTANCE self review: {key}")
        reviewed = record.get("reviewed_on")
        require(isinstance(reviewed, str) and date.fromisoformat(reviewed).isoformat() == reviewed,
                f"ACCEPTANCE invalid review date: {key}")
        require(isinstance(record.get("artifact_sha256"), str) and DIGEST.fullmatch(record["artifact_sha256"]),
                f"ACCEPTANCE missing artifact manifest: {key}")
        approved[key] = record
        row["tested_revision"] = revision
        row["review_id"] = record["review_id"]
    if "M5-2c" in approved:
        require("M5-2b" in approved and all(approved["M5-2b"][k] == approved["M5-2c"][k]
                for k in ("revision", "artifact_sha256", "packages")),
                "ACCEPTANCE published release differs from approved candidate")


def task_context(root, key, source):
    def page(name):
        return (root / "docs" / (name + ".md")).read_text(encoding="utf-8")

    pending, records = read_registers(page("FEATURES"), page("TASKS"), page("ACCEPTANCE"))
    scenarios = page("ARCHITECTURE-ACCEPTANCE")
    check_scenarios(scenarios, records.keys() - INDEPENDENT)
    check_approvals(root, records)
    require(key in records or key in pending, f"Unknown task or feature: {key}")
    selected = []
    for task, record in records.items():
        if key != task and key not in record["features"]:
            continue
        details = {}
        for line in scenarios.splitlines():
            if line.startswith("| V") and f"[{task}](ACCEPTANCE.md#" in line:
                number, goal, action, expected, _ = (s.strip() for s in line.strip("|").split("|"))
                details[number] = {"goal": goal, "action": action, "expected": expected}
        record["scenarios"] = details
        if task == "M3-2j":
            record["required_digests"] = {"inputs": sorted(CHALLENGE_INPUTS)}
        elif task in {"M5-2b", "M5-2c"}:
            record["required_digests"] = {"packages": sorted(RELEASE_FILES)}
        if task == "M0-1a":
            fixture = Path(__file__).with_name("fixtures") / "iris-next-baseline.json"
            record["baseline_source"] = parse_evidence_json(fixture.read_text(encoding="utf-8"))["source"]
        record["references"] = [f"docs/{name}.md#{task.lower()}" for name in ("TASKS", "ACCEPTANCE")]
        record["affected_scenarios"] = sorted(
            line.split("|")[1].strip() for line in scenarios.splitlines()
            if line.startswith("| V") and any(f"[{k}](ACCEPTANCE.md#" in line
                                              for k in record["affected_tasks"]))
        selected.append(record)
    return {"schema": 1, "query": key, "revision": source[0], "dirty": source[1], "tasks": selected,
            "evidence": "not_checked", "manual_review_required": True}


def verify_evidence(context, receipt, base):
    """Validate a summary for human review. Never approve a task or follow artifact links."""
    key = context["query"]
    require(re.fullmatch(TASK, key), "Verify one task at a time")
    require(context["revision"] and context["dirty"] is False, "Need a clean, identified candidate")
    require(isinstance(receipt, dict) and type(receipt.get("schema")) is int and receipt["schema"] == 1
            and receipt.get("task") == key, "Wrong task or receipt schema")
    require(receipt.get("base") == base and receipt.get("revision") == context["revision"]
            and receipt.get("dirty") is False, "Wrong baseline or stale candidate")
    checks = receipt.get("checks")
    require(isinstance(checks, list) and checks, "Missing evidence")
    observed = set()
    for check in checks:
        require(isinstance(check, dict), "Malformed check")
        name = check.get("id")
        require(isinstance(name, str) and name.strip() and name not in observed, "Missing or duplicate check")
        observed.add(name)
        require(check.get("status") == "passed" and type(check.get("matched")) is int
                and check["matched"] > 0, f"No successful cases: {name}")
        digest = check.get("sha256")
        require(isinstance(digest, str) and DIGEST.fullmatch(digest), f"Missing digest: {name}")
    missing = set(context["tasks"][0]["required_checks"]) - observed
    require(not missing, f"Missing checks: {sorted(missing)}")
    if key == "M3-2j" or key in {"M5-2b", "M5-2c"}:
        field, keys = (("inputs", CHALLENGE_INPUTS) if key == "M3-2j" else ("packages", RELEASE_FILES))
        digests = receipt.get(field)
        require(isinstance(digests, dict) and keys == digests.keys()
                and all(isinstance(v, str) and DIGEST.fullmatch(v) for v in digests.values()),
                f"Missing or invalid {field} digest: {key}")


def print_task(root, args, source):
    context = task_context(root, args.id, source)
    if args.verify is not None:
        try:
            require(args.base and COMMIT.fullmatch(args.base), "Supply the expected full base commit with --base")
            verify_evidence(context, parse_evidence_json(args.verify.read_text(encoding="utf-8")), args.base)
        except (OSError, ValueError) as error:
            raise ValueError(f"IRIS-TEST-001: {error}") from error
        context.update(evidence="summary_valid", base=args.base)
    else:
        require(args.base is None, "--base requires --verify")
    # Preserve readable Chinese on UTF-8 terminals and valid JSON on legacy Windows pipes.
    ascii_only = (sys.stdout.encoding or "").lower() != "utf-8"
    print(json.dumps(context, ensure_ascii=ascii_only, indent=2))
    return 0
