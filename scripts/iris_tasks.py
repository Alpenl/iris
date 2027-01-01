"""Read Iris Next registers for the CLI and the offline documentation checks."""
from collections import Counter, defaultdict
from datetime import date
from graphlib import CycleError, TopologicalSorter
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import subprocess
import sys

if __package__:
    from .docs_baseline import check_baseline
    from .run_evidence import COMMIT, DIGEST, parse_evidence_json, source_state
else:
    from docs_baseline import check_baseline
    from run_evidence import COMMIT, DIGEST, parse_evidence_json, source_state


TASK = r"M\d+-\d+[a-z]+"
FEATURE = r"F\d{2,}"
# Decisions 0003–0007. Adding a group or changing a classification must not silently
# remove a desktop commitment from the release gate.
INDEPENDENT = {
    "M0-6d", *(f"M0-5{letter}" for letter in "abcdefghi"),
    "M2-1i", "M3-2f", "M3-2m", "M3-2i", "M3-2k", "M3-2l", "M3-3b", "M3-3d", "M3-3e",
    "M4-1b", "M4-1c", "M4-1d", "M4-1e", "M4-2c", "M4-2d", "M4-2e", "M4-2f",
}
# docs/PRIVACY.md and docs/TASKS.md require sync (M4-1b), device switch/revocation
# (M4-1c), disaster recovery (M4-1d), and hosted login (M4-1e) to ship together
# whenever sync is enabled; standalone hosted login (M4-1e) stays allowed alone.
SYNC_DELIVERY = frozenset({"M4-1b", "M4-1c", "M4-1d", "M4-1e"})
SYNC_COUPLED = frozenset({"M4-1b", "M4-1c", "M4-1d"})


def require(condition, message):
    if not condition:
        raise ValueError(message)


def acceptance_floor():
    """Independent commitments from the last reviewed revision and decision 0007."""
    path = Path(__file__).with_name("fixtures") / "iris-next-acceptance.json"
    return parse_evidence_json(path.read_text(encoding="utf-8"))


def rechecks(page, keys):
    """Extra consumers of a changed behavior. These do not block parallel work."""
    header = "| 变更来源 | 需复验 |"
    require(page.count(header) == 1, "TASKS missing or duplicate recheck table")
    lines = page.split(header)[1].strip().split("\n\n")[0].splitlines()
    require(lines[0] == "| --- | --- |", "TASKS malformed recheck table")
    targets = {}
    for line in lines[1:]:
        cells = [s.strip() for s in line.strip("|").split("|")]
        require(len(cells) == 2, f"TASKS invalid recheck: {line}")
        key, values = cells[0], cells[1].split()
        require(key in keys and key not in targets and values and key not in values
                and len(values) == len(set(values)) and set(values) <= keys,
                f"TASKS invalid recheck: {line}")
        targets[key] = values
    require(targets, "TASKS empty recheck table")
    return targets


def check_minimums(records, assignments, retests):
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
    for task, upstream in ancestors.items():
        if task.startswith(("M0-3", "M0-6", "M1-1")):
            require("M0-1a" not in upstream, f"TASKS isolated work waits for legacy install: {task}")
    for key, parents in floor["requires"].items():
        affected = [key] if key in records else [k for k in records if re.fullmatch(key + "[a-z]+", k)]
        require(affected, f"TASKS unknown prerequisite group: {key}")
        for task in affected:
            missing = set(parents) - ancestors[task]
            require(not missing, f"TASKS missing prerequisite: {task} {sorted(missing)}")

    consumers = defaultdict(set)
    for k, row in records.items():
        row["recheck_targets"] = sorted(retests.get(k, []))
        consumers[k].update(row["recheck_targets"])
        for parent in graph[k]:
            consumers[parent].add(k)
        if not k.startswith("M5-") and not row["independent"]:
            consumers[k].add("M5-1e")
    for k, row in records.items():
        # Recheck relations can be mutual. Never include the source in its own result.
        seen, todo = {k}, [k]
        while todo:
            for child in consumers[todo.pop()] - seen:
                seen.add(child)
                todo.append(child)
        row["affected_tasks"] = sorted(seen - {k})
    # Guard actual consumers, including indirect paths, rather than a copy of the whole graph.
    require(floor.get("rechecks"), "TASKS missing recheck baseline")
    for key, targets in floor["rechecks"].items():
        require(key in records and targets and set(targets) <= set(records[key]["affected_tasks"]),
                f"TASKS missing recheck consumer of {key}")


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


def registration_pages(before_tasks, before_acceptance, key, rel):
    """Only tick the named row and prepend one receipt. Keep old evidence byte-for-byte."""
    if not re.fullmatch(TASK, key) or not re.fullmatch(rf"records/{key}/[0-9a-f]{{64}}\.json", rel):
        return False
    tag = f'<a id="{key.lower()}"></a>'
    mark = "- [ ] " + tag
    if before_tasks.count(mark) != 1:
        return False
    prefix = f"| {tag}{key} |"
    rows = [line for line in before_acceptance.splitlines() if line.startswith(prefix)]
    if len(rows) != 1 or rel in before_acceptance:
        return False
    body, status, end = rows[0].rsplit("|", 2)
    match = re.fullmatch(r" (待验|失败|缺少环境|部分通过)( .*)? ", status)
    if not match or end:
        return False
    new = f"{body}| 通过 [回执]({rel}){match[2] or ''} |"
    return before_tasks.replace(mark, "- [x] " + tag), before_acceptance.replace(rows[0], new)


def git(root, *args):
    # Match source_state: a hook or an earlier session can still point at
    # another worktree's refs or index. Never use them for local receipts.
    env = dict(os.environ, GIT_NO_LAZY_FETCH="1")
    for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"):
        env.pop(key, None)
    result = subprocess.run(["git", "--no-optional-locks", "--git-dir=.git", *args], cwd=root, env=env,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    require(result.returncode == 0, f"Cannot verify {args[0]} in local Git history")
    return result.stdout.decode("utf-8")


def check_checkout(root, expected):
    revision, dirty = source_state(root)
    require(revision and revision == expected and dirty is False,
            "Need the same clean checkout after verification")


def check_base(root, base, candidate):
    require(isinstance(base, str) and COMMIT.fullmatch(base)
            and git(root, "cat-file", "-t", base).strip() == "commit", "Invalid base commit")
    git(root, "merge-base", "--is-ancestor", base, candidate)


def registration_keys(root, candidate, head):
    """Check C..D against the Git objects, including a batch or successive registrations."""
    require(candidate and COMMIT.fullmatch(candidate) and candidate != head, "Missing distinct tested revision")
    git(root, "merge-base", "--is-ancestor", candidate, head)
    raw = git(root, "diff", "--raw", "--no-ext-diff", "--no-textconv", "--no-renames", candidate, head, "--")
    tables = ["docs/TASKS.md", "docs/ACCEPTANCE.md"]
    pages = tuple(git(root, "show", f"{candidate}:{name}") for name in tables)
    seen = set()
    for line in raw.splitlines():
        old, new, _, _, state, path = line.split(maxsplit=5)
        if path in tables:
            require((old, new, state) == (":100644", "100644", "M"), "Unexpected register file mode")
            continue
        match = re.fullmatch(r"docs/(records/(" + TASK + r")/[0-9a-f]{64}\.json)", path)
        require(match and (old, new, state) == (":000000", "100644", "A"),
                "Registration changes files beyond the registers and new receipts")
        rel, item = match.groups()
        receipt = decode_receipt(item, rel, git(root, "show", f"{head}:{path}").encode())
        require(receipt.get("revision") == candidate, "Mixed candidates in registration")
        check_base(root, receipt.get("base"), candidate)
        pages = registration_pages(*pages, item, rel)
        require(pages, f"Unexpected prior result: {item}")
        seen.add(item)
    require(seen and pages == tuple(git(root, "show", f"{head}:{name}") for name in tables),
            "Registration differs from the tested candidate")
    return seen


def check_registration(root, row, head):
    keys = registration_keys(root, row.get("tested_revision"), head)
    require(row["id"] in keys, "Missing task in registration")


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
        if key == "M0-6d":
            records[key]["required_any_platform"] = list(DESKTOP)
        if key in ("M3-2h", "M4-1b"):
            records[key]["required_checks"].extend(DESKTOP)
        if key == "M3-2m":
            records[key]["required_checks"].append("webview-resolution")
        if key == "M3-2d":
            records[key]["required_checks"].append("windows")
        results[key] = closed
    require(checklist.keys() == results.keys(), f"ACCEPTANCE missing: {sorted(checklist.keys() - results.keys())}")
    require(f"桌面 {len(records) - len(independent)} 项含末三步，独立启用 {len(independent)} 项" in tasks,
            "TASKS wrong delivery totals")
    check_minimums(records, assignments, rechecks(tasks, set(checklist)))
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


BASELINES = {"M0-1a", "M0-1b", "M0-1d"}
CANDIDATE = ("M5-1e", "M5-2a", "M5-2b", "M5-2c")


def digest(value):
    return isinstance(value, str) and DIGEST.fullmatch(value)


def check_receipt(key, row, record):
    """The same public field and review rules apply before and after registration."""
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
    if key in BASELINES:
        fields.add("baseline_sha256")
        require(digest(record.get("baseline_sha256")), f"ACCEPTANCE missing baseline: {key}")
    if key == "M0-6e":
        fields.add("pptx")
        require(record.get("pptx") in ("included", "deferred"), "ACCEPTANCE missing PPTX decision")
    if key in CANDIDATE:
        fields.update(("packages", "enabled", "support_sha256", "coverage_sha256"))
        enabled = record.get("enabled")
        require(isinstance(enabled, list) and all(isinstance(k, str) and k in INDEPENDENT for k in enabled)
                and enabled == sorted(set(enabled)), f"ACCEPTANCE invalid enabled tasks: {key}")
        check_enabled_coupling(enabled, key)
        for field in ("support_sha256", "coverage_sha256"):
            require(digest(record.get(field)), f"ACCEPTANCE missing {field}: {key}")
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


def check_enabled_coupling(enabled, key):
    selected = set(enabled)
    require("M0-6d" not in selected, f"ACCEPTANCE WebView investigation is evidence only: {key}")
    require("M4-2f" not in selected or "M4-2e" in selected,
            f"ACCEPTANCE attachments require the text feedback service: {key}")
    if selected & SYNC_COUPLED:
        missing = sorted(SYNC_DELIVERY - selected)
        require(not missing, f"ACCEPTANCE incomplete sync delivery: {key} needs {missing}")


def delivery_inputs(enabled):
    # The investigation is required evidence, never itself a shipped feature.
    return set(enabled) | ({"M0-6d"} if "M3-2m" in enabled else set())


def coverage_digest(records, enabled, stage="M5-1e"):
    """Bind inputs, never the receipt being generated. Each release step also binds the previous one."""
    require(stage in CANDIDATE, f"Unknown candidate stage: {stage}")
    links = {}
    included = delivery_inputs(enabled)
    earlier = set(CANDIDATE[:CANDIDATE.index(stage)])
    for k, row in records.items():
        desktop = k not in INDEPENDENT and (
            not k.startswith("M5-") or (stage != "M5-1e" and k.startswith("M5-1")) or k in earlier
        )
        if k in included or desktop:
            require(row["status"] == "通过", f"ACCEPTANCE incomplete candidate coverage: {k}")
            links[k] = row["evidence_links"][0]
    return sha256(json.dumps(links, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def check_consistency(records, approved):
    sources = {approved[k]["baseline_sha256"] for k in BASELINES & approved.keys()}
    require(len(sources) < 2, "ACCEPTANCE inconsistent legacy baseline")
    pptx = approved.get("M0-6e", {}).get("pptx")
    if "M3-2h" in approved:
        require(pptx and (pptx == "deferred" or "M3-2f" in approved),
                "ACCEPTANCE unresolved PPTX delivery at SDK freeze")
    reference = None
    for k in CANDIDATE:
        if k not in approved:
            continue
        record = approved[k]
        enabled = set(record["enabled"])
        require(enabled <= approved.keys(), f"ACCEPTANCE unapproved enabled tasks: {k}")
        delivered = delivery_inputs(enabled)
        require(delivered <= approved.keys(),
                f"ACCEPTANCE incomplete WebView delivery: {k}")
        check_enabled_coupling(enabled, k)
        for item in enabled:
            require(set(records[item]["requires"]) & INDEPENDENT <= delivered,
                    f"ACCEPTANCE missing enabled dependency: {item}")
        if pptx:
            require(("M3-2f" in enabled) == (pptx == "included"), f"ACCEPTANCE PPTX scope mismatch: {k}")
        require(record["coverage_sha256"] == coverage_digest(records, enabled, k),
                f"ACCEPTANCE stale candidate coverage: {k}")
        identity = tuple(record[f] for f in ("revision", "artifact_sha256", "packages", "enabled",
                                             "support_sha256"))
        require(reference is None or reference == identity, f"ACCEPTANCE different candidate: {k}")
        reference = identity
    for previous, step in zip(CANDIDATE, CANDIDATE[1:]):
        require(step not in approved or previous in approved,
                f"ACCEPTANCE missing prior candidate result: {step} needs {previous}")


def read_receipt(root, key, rel):
    require(re.fullmatch(rf"records/{key}/[0-9a-f]{{64}}\.json", rel), f"ACCEPTANCE wrong receipt path: {key}")
    path = root / "docs" / rel
    require(path.resolve() == root.resolve() / "docs" / rel and path.is_file(),
            f"ACCEPTANCE missing or redirected record: {key}")
    return decode_receipt(key, rel, path.read_bytes())


def decode_receipt(key, rel, raw):
    require(sha256(raw).hexdigest() == Path(rel).stem, f"ACCEPTANCE altered receipt: {key}")
    record = parse_evidence_json(raw.decode("utf-8"))
    require(isinstance(record, dict) and record.get("task") == key, f"ACCEPTANCE wrong receipt task: {key}")
    if "lost_sha256" in record:
        require(set(record) == {"schema", "task", "lost_sha256", "incident_id", "review_id",
                                "reported_by", "reviewed_by", "reviewed_on"}
                and type(record["schema"]) is int and record["schema"] == 1
                and digest(record["lost_sha256"])
                and all(isinstance(record[k], str) and re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9._-]{0,95}", record[k])
                        for k in ("incident_id", "review_id", "reported_by", "reviewed_by"))
                and record["reported_by"].casefold() != record["reviewed_by"].casefold()
                and isinstance(record["reviewed_on"], str)
                and date.fromisoformat(record["reviewed_on"]).isoformat() == record["reviewed_on"],
                f"ACCEPTANCE invalid incident: {key}")
    return record


def check_approvals(root, records):
    """Historical bytes stay verifiable after reopening. Only the active first link confers approval."""
    approved = {}
    for key, row in records.items():
        links = row["evidence_links"]
        closed = row["status"] == "通过"
        if closed:
            require(links and links[0].startswith("records/"), f"ACCEPTANCE missing receipt: {key}")
        require(len(set(links)) == len(links), f"ACCEPTANCE duplicate evidence: {key}")
        for index, rel in enumerate(links):
            if not rel.startswith("records/"):
                continue
            record = read_receipt(root, key, rel)
            if closed and index == 0:
                check_receipt(key, row, record)
                approved[key] = record
    check_consistency(records, approved)
    for key, record in approved.items():
        records[key].update(tested_revision=record["revision"], review_id=record["review_id"])
    return approved


def history_scope(root):
    if not (root / ".git").exists():
        return "unavailable"
    return "shallow" if git(root, "rev-parse", "--is-shallow-repository").strip() == "true" else "local"


def check_history(root, records, *, full=False):
    """Fast local reference check. Only the formal gate walks effective registration history."""
    links = {rel for row in records.values() for rel in row["evidence_links"] if rel.startswith("records/")}
    folder = root / "docs" / "records"
    if (root / ".git").exists():
        tracked = set(git(root, "ls-files", "-z", "--", "docs/records").split("\0"))
        require(all("docs/" + rel in tracked for rel in links), "ACCEPTANCE untracked receipt")
    if folder.exists():
        for path in folder.rglob("*.json"):
            rel = path.relative_to(root / "docs").as_posix()
            require(rel in links, f"ACCEPTANCE unreferenced historical receipt: {rel}")
    if full:
        audit_history(root, records, links)


def audit_history(root, records, links):
    """Follow the original registrations, including those inherited from a merged rewrite branch."""
    require(history_scope(root) == "local", "Complete Git history required for registration")
    log = git(root, "log", "--full-history", "--reverse", "--topo-order", "--format=commit:%H",
              "--diff-merges=first-parent", "-p", "-U0", "--no-ext-diff", "--no-textconv",
              "--no-renames", "--", "docs/ACCEPTANCE.md")
    first, incidents, withdrawn = {}, set(), set()
    # Compare both sides of a row edit. A wording-only change keeps the active first link.
    removed, added = set(), set()
    for line in log.splitlines():
        if line.startswith("commit:"):
            withdrawn.update(removed - added)
            removed.clear()
            added.clear()
            head = line[7:]
            continue
        match = re.match(r"^[+-]\| <a [^>]+></a>(" + TASK + r") \|", line)
        if not match:
            continue
        key = match[1]
        result = line.rsplit("|", 2)[-2].strip()
        path = r"(records/" + key + r"/[0-9a-f]{64}\.json)"
        if line.startswith("+"):
            incidents.update(re.findall(r"\[事故\]\(" + path + r"\)", result))
        active = re.match(r"通过 \[[^\]]+\]\(" + path + r"\)", result)
        if not active:
            continue
        rel = active[1]
        if line.startswith("-"):
            removed.add(rel)
        else:
            added.add(rel)
            first.setdefault(rel, head)
    withdrawn.update(removed - added)

    # An independently reviewed loss record is historical only, never a replacement approval.
    lost = set()
    for key, row in records.items():
        for rel in row["evidence_links"]:
            if not rel.startswith("records/"):
                continue
            item = read_receipt(root, key, rel)
            if "lost_sha256" in item:
                original = f"records/{key}/{item['lost_sha256']}.json"
                require(original in first and original not in links and original not in lost,
                        f"Invalid incident reference: {key}")
                lost.add(original)
            else:
                require(rel in first, f"Unregistered historical result: {rel}")
    missing = (first.keys() | incidents) - links - lost
    require(not missing, f"ACCEPTANCE lost historical receipt: {sorted(missing)}")
    checked = {}
    registrations = Counter(first.values())
    for key, row in records.items():
        if row.get("status") != "通过":
            continue
        rel = row["evidence_links"][0]
        require(rel not in withdrawn, f"Reused withdrawn receipt: {key}")
        candidate = row.get("tested_revision")
        pair = (candidate, first[rel])
        if pair not in checked:
            checked[pair] = registration_keys(root, *pair)
        require(key in checked[pair], f"Missing registration: {key}")
        if key in CANDIDATE:
            # A correct final table cannot retroactively supply a predecessor
            # missing from the tested revision's actual registration chain.
            require(registrations[first[rel]] == 1, "Register release phases separately")
            require(set(CANDIDATE[:CANDIDATE.index(key)]) <= checked[pair],
                    f"Missing prior candidate registration: {key}")


def task_context(root, key, source):
    def page(name):
        return (root / "docs" / (name + ".md")).read_text(encoding="utf-8")

    pending, records = read_registers(page("FEATURES"), page("TASKS"), page("ACCEPTANCE"))
    scenarios = page("ARCHITECTURE-ACCEPTANCE")
    check_scenarios(scenarios, records.keys() - INDEPENDENT)
    require(key in records or key in pending or key == "ready", f"Unknown task or feature: {key}")
    context = {"schema": 1, "query": key, "revision": source[0], "dirty": source[1],
               "evidence": "not_checked", "manual_review_required": True,
               "history": "unavailable", "history_audited": False}
    try:
        context["history"] = history_scope(root)
        approved = check_approvals(root, records)
        check_history(root, records)
    except (ValueError, OSError, RuntimeError) as exc:
        # Recovery needs the graph even when the old evidence is gone. Never authorize with this result.
        error = "Cannot read local Git history or evidence" if isinstance(exc, OSError) else str(exc)
        context.update(evidence="invalid", error=error)
        approved = {}
    if approved.get("M0-6e", {}).get("pptx") == "included" and "M3-2f" not in approved:
        records["M3-2h"]["blocked_by"].append("M3-2f")
    if "M5-1e" in records:
        missing = {k for k in records if not k.startswith("M5-") and k not in INDEPENDENT and k not in approved}
        records["M5-1e"]["blocked_by"] = sorted(missing | set(records["M5-1e"]["blocked_by"]))
    if "M3-2f" in records and ("error" in context or approved.get("M0-6e", {}).get("pptx") == "included"):
        scenarios = re.sub(r"(?m)^(\| V06 .*?) \|$", r"\1 [M3-2f](ACCEPTANCE.md#m3-2f) |", scenarios)
        records["M3-2f"]["affected_tasks"] = sorted(set(records["M3-2f"]["affected_tasks"]) |
                                                  {"M3-2h", *records["M3-2h"]["affected_tasks"]})
    if key == "ready":
        context["tasks"] = [] if "error" in context else [
            {k: row[k] for k in ("id", "summary", "independent")} for row in records.values()
            if not row["blocked_by"] and row["status"] != "通过"]
        return context
    selected = []
    for task, record in records.items():
        if key != task and key not in record["features"]:
            continue
        details = {}
        for line in scenarios.splitlines():
            if line.startswith("| V") and f"[{task}](ACCEPTANCE.md#" in line:
                number, goal, action, expected, _ = (s.strip() for s in line.strip("|").split("|"))
                details[number] = {"goal": goal, "action": action, "expected": expected,
                                   "other_steps": [k for k in re.findall(r"\[(" + TASK + r")\]", line)
                                                   if k != task]}
        record["scenarios"] = details
        # A changed optional input can invalidate an enabled dependent as well.
        impacted = {task, *record["affected_tasks"]}
        if impacted & INDEPENDENT and ("error" in context or
                impacted.intersection(approved.get("M5-1e", {}).get("enabled", []))):
            record["affected_tasks"] = sorted(set(record["affected_tasks"]) | set(CANDIDATE))
        if task in CANDIDATE and not context.get("error") and not record["blocked_by"]:
            enabled = approved.get("M5-1e", {}).get("enabled")
            if enabled is not None:
                context["candidate_enabled"] = enabled
                context["candidate_coverage"] = coverage_digest(records, enabled, task)
        if task == "M3-2j":
            record["required_digests"] = {"inputs": sorted(CHALLENGE_INPUTS)}
        elif task in CANDIDATE:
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
    return dict(context, tasks=selected)


def verify_evidence(context, receipt, base):
    """Validate a summary for human review. Never approve a task or follow artifact links."""
    require(context.get("evidence") != "invalid", "Cannot verify while archived evidence is invalid")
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
    row = context["tasks"][0]
    if platforms := row.get("required_any_platform"):
        require(observed.intersection(platforms), "Need a real risk-platform probe")
    missing = set(row["required_checks"]) - observed
    require(not missing, f"Missing checks: {sorted(missing)}")
    if key == "M3-2j" or key in CANDIDATE:
        field, keys = (("inputs", CHALLENGE_INPUTS) if key == "M3-2j" else ("packages", RELEASE_FILES))
        digests = receipt.get(field)
        require(isinstance(digests, dict) and keys == digests.keys()
                and all(isinstance(v, str) and DIGEST.fullmatch(v) for v in digests.values()),
                f"Missing or invalid {field} digest: {key}")


def load_records(root, *, full=False, expected_head=None):
    if full and expected_head is None:
        expected_head, dirty = source_state(root)
        require(expected_head and dirty is False, "Need a clean checkout for history audit")
    pages = [(root / "docs" / f"{name}.md").read_text(encoding="utf-8")
             for name in ("FEATURES", "TASKS", "ACCEPTANCE")]
    _, rows = read_registers(*pages)
    approved = check_approvals(root, rows)
    check_history(root, rows, full=full)
    if full:
        check_checkout(root, expected_head)
    return rows, approved


def validate_proposal(root, head, rows, approved, proposals):
    """Validate the prospective register without touching the checkout or granting approval."""
    require(proposals, "Empty registration")
    pending, updates = {}, {}
    candidate = None
    for key, raw in proposals.items():
        require(key in rows and key not in approved, f"Unknown or already approved task: {key}")
        record = parse_evidence_json(raw.decode("utf-8"))
        check_receipt(key, rows[key], record)
        if candidate is None:
            candidate = record["revision"]
            if head != candidate:
                registration_keys(root, candidate, head)
        require(candidate == record["revision"], "Mixed candidates")
        check_base(root, record["base"], candidate)
        missing = set(rows[key]["requires"]) - approved.keys() - proposals.keys()
        require(not missing, f"Unmet prerequisites: {key} {sorted(missing)}")
        rel = f"records/{key}/{sha256(raw).hexdigest()}.json"
        require(rel not in rows[key]["evidence_links"], f"Reused historical receipt: {key}")
        pending[key] = record
        updates[key] = dict(rows[key], status="通过", evidence_links=[rel, *rows[key]["evidence_links"]])
    # Neither a stale checkout nor a later failing row may leak a proposed
    # first link into a subsequent attempt using the same in-memory register.
    check_consistency(rows | updates, approved | pending)
    check_checkout(root, head)
    rows.update(updates)


def print_task(root, args, source):
    context = task_context(root, args.id, source)
    public = getattr(args, "verify_receipt", None)
    if args.verify is not None or public is not None:
        try:
            require(args.base and COMMIT.fullmatch(args.base), "Supply the expected full base commit with --base")
            raw = (public or args.verify).read_bytes()
            record = parse_evidence_json(raw.decode("utf-8"))
            if public:
                require(source[0] and source[1] is False and isinstance(record, dict)
                        and record.get("base") == args.base, "Need a clean checkout and matching baseline")
                rows, approved = load_records(root)
                validate_proposal(root, source[0], rows, approved, {args.id: raw})
            else:
                verify_evidence(context, record, args.base)
                check_checkout(root, source[0])
        except (OSError, ValueError) as error:
            raise ValueError(f"IRIS-TEST-001: {error}") from error
        context.update(evidence="receipt_valid" if public else "summary_valid", base=args.base)
    elif getattr(args, "registration", False):
        require(not args.base and re.fullmatch(TASK, args.id) and "error" not in context
                and source[0] and source[1] is False, "Need one task in a clean valid registration checkout")
        check_registration(root, context["tasks"][0], source[0])
        load_records(root, full=True, expected_head=source[0])
        context.update(evidence="registration_valid", history_audited=True)
    else:
        require(args.base is None, "--base requires --verify or --verify-receipt")
    # Preserve readable Chinese on UTF-8 terminals and valid JSON on legacy Windows pipes.
    ascii_only = (sys.stdout.encoding or "").lower() != "utf-8"
    print(json.dumps(context, ensure_ascii=ascii_only, indent=2))
    return 0
