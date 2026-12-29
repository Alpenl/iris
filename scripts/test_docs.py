"""Offline checks for Markdown links and the Iris engineering registers."""
from collections import Counter, defaultdict
from graphlib import CycleError, TopologicalSorter
from pathlib import Path
import posixpath
import re
import subprocess
import unittest
from urllib.parse import unquote

if __package__:
    from .docs_baseline import check_baseline
else:
    from docs_baseline import check_baseline

ROOT = Path(__file__).resolve().parents[1]
TASK = r"M\d+-\d+[a-z]+"
FEATURE = r"F\d{2,}"
# Decision 0003. Adding a group or changing a classification must not silently
# remove a desktop commitment from the release gate.
INDEPENDENT = {
    *(f"M0-5{letter}" for letter in "abcdefghi"),
    "M2-1i", "M3-2i", "M3-3b", "M3-3d", "M3-3e",
    "M4-1b", "M4-1c", "M4-1d", "M4-1e", "M4-2c", "M4-2d", "M4-2e",
}


def prose(text):
    """Skip fenced examples in the repository’s Markdown subset."""
    fence = None
    for number, line in enumerate(text.splitlines(), 1):
        if fence:
            if re.fullmatch(r" {0,3}" + fence + r"\s*", line):
                fence = None
            continue
        mark = re.match(r" {0,3}(\x60{3,}|~{3,})", line)
        if mark:
            fence = mark[1][0] + "{%d,}" % len(mark[1])
            continue
        yield number, line


def anchors(text):
    names = set()
    for _, line in prose(text):
        names.update(re.findall(r'<a (?:id|name)="([^"]+)"', line))
        heading = re.match(r"^#{1,6}\s+(.+)", line)
        if heading:
            title = re.sub(r"\[(.*?)\]\(.*?\)", r"\1", heading[1]).strip().lower()
            slug = re.sub(r"[^\w -]", "", title).replace(" ", "-")
            name = slug
            i = 0
            while name in names:
                i += 1
                name = f"{slug}-{i}"
            names.add(name)
    return names


def link_errors(pages, files):
    ids = {path: anchors(text) for path, text in pages.items()}
    for page, text in pages.items():
        for number, line in prose(text):
            line = re.sub(r"(\x60+)[^\x60]*?\1", "", line)
            for dest in re.findall(r"\]\((<[^>]+>|[^\s()]+)\)", line):
                dest = dest.strip("<>")
                if re.match(r"^[A-Za-z][A-Za-z0-9+.-]*:", dest):
                    continue
                rel, _, fragment = unquote(dest).partition("#")
                target = posixpath.normpath(posixpath.join(posixpath.dirname(page), rel)) if rel else page
                if target not in files:
                    yield f"{page}:{number} missing target {dest}"
                elif fragment and target in ids:
                    lines = re.fullmatch(r"L(\d+)(?:-L(\d+))?", fragment)
                    if lines:
                        if 1 <= int(lines[1]) <= int(lines[2] or lines[1]) <= len(pages[target].splitlines()):
                            continue
                    if fragment not in ids[target]:
                        yield f"{page}:{number} missing anchor {dest}"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def signed_off(key, result):
    """Evidence text is not part of the status. Explanations live in linked records."""
    status, _, evidence = result.partition(" ")
    closed = status in {"通过", "经审查不适用"}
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
    expected = {f"V{i:02}" for i in range(1, 11)}
    for row in page.splitlines():
        if not row.startswith("| V"):
            continue
        cells = [cell.strip() for cell in row.strip("|").split("|")]
        key = cells[0]
        require(len(cells) == 5 and all(cells) and key in expected, f"Invalid or duplicate scenario: {key}")
        expected.remove(key)
        for link in cells[-1].split():
            match = re.fullmatch(r"\[(" + TASK + r")\]\(ACCEPTANCE\.md#([^)]+)\)", link)
            require(match and match[1] in desktop and not match[1].startswith("M5-2")
                    and match[1].lower() == match[2], f"Invalid scenario evidence: {key} {link}")
    require(not expected, f"Missing architecture scenarios: {sorted(expected)}")


def check_registers(features, tasks, acceptance):
    """Return all still-open nodes per feature, including required follow-ups."""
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
        require(key not in independent or not cells[-1].startswith("经审查不适用"),
                f"ACCEPTANCE independent task requires real verification: {key}")
        require(closed == done, f"ACCEPTANCE status differs from TASKS: {key}")
        results[key] = closed
    require(checklist.keys() == results.keys(), f"ACCEPTANCE missing: {sorted(checklist.keys() - results.keys())}")
    complete = {key for key, done in results.items() if done}
    for key in complete:
        require(graph[key] <= complete, f"ACCEPTANCE unmet prerequisites: {key} {sorted(graph[key] - complete)}")
    pending = {feature: {first} - complete for feature, first in assignments.items()}
    for key, features_here in reviews.items():
        if key not in complete:
            for feature in features_here:
                pending[feature].add(key)
    return pending


class DocumentationTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tracked = subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT).decode().split("\0")
        cls.files, cls.pages = set(), {}
        for name in filter(None, tracked):
            path = ROOT / name
            if not path.is_file() or path.is_symlink() or not path.resolve().is_relative_to(ROOT):
                continue
            cls.files.add(name)
            if name.endswith(".md"):
                cls.pages[name] = path.read_text(encoding="utf-8")
        cls.files.update(parent.as_posix() for f in list(cls.files) for parent in Path(f).parents)
        cls.registers = tuple(cls.pages[f"docs/{key}.md"] for key in ("FEATURES", "TASKS", "ACCEPTANCE"))
        # Simulations must still work after the real project starts signing off rows.
        features, tasks, acceptance = cls.registers
        cls.blank = (features, tasks.replace("- [x] <a ", "- [ ] <a "), re.sub(
            r'(?m)^(\| <a id="m.*\|) [^|]* \|$', r"\1 待验 |", acceptance))

    def with_evidence(self, keys):
        features, tasks, rows = self.blank
        for key in keys:
            marker = f'<a id="{key.lower()}"></a>'
            tasks = tasks.replace("- [ ] " + marker, "- [x] " + marker)
            prefix = "| " + marker
            record = next(line for line in rows.splitlines() if line.startswith(prefix))
            rows = rows.replace(record, record.replace("待验 |", "通过 [历史失败与修复](README.md) |"))
        return features, tasks, rows

    def test_local_links(self):
        self.assertEqual(list(link_errors(self.pages, self.files)), [])

    def test_workflow_inventory(self):
        page = self.pages["docs/AUTOMATION.md"]
        for path in sorted(self.files):
            if path.startswith(".github/workflows/") and path.endswith((".yml", ".yaml")):
                self.assertIn(f"](../{path})", page, f"Document the trigger and scope of {path}")

    def test_registers(self):
        check_registers(*self.registers)

    def test_architecture_scenarios(self):
        page = self.pages["docs/ARCHITECTURE-ACCEPTANCE.md"]
        tasks = self.registers[1]
        keys = set(re.findall(r'<a id="[^"]+"></a>\*\*(' + TASK + r")\*\*", tasks))
        _, independent = dependency_graph(tasks, keys)
        desktop = keys - independent
        check_scenarios(page, desktop)
        for before, after in [
            ("| V09 |", "| V08 |"),
            ("| V02 |", "| V11 |"),
            ("[M0-3b](ACCEPTANCE.md#m0-3b)", "[M0-3b](ACCEPTANCE.md#m0-4c)"),
            ("[M0-3b](ACCEPTANCE.md#m0-3b)", "[M4-2e](ACCEPTANCE.md#m4-2e)"),
        ]:
            with self.subTest(after=after), self.assertRaisesRegex(ValueError, "scenario"):
                check_scenarios(page.replace(before, after, 1), desktop)

    def test_frozen_actions_and_settings(self):
        features = self.registers[0]
        for before, after in [
            ("`toggle_pause`", ""), ("`seek_step`", "—"),
            ("`toggle_pause`", "`toggle_pause` `toggle_pause`"),
            ("`volume`", "`volume` `volume`"),
            ("`toggle_pause`", "`renamed_pause`"),
            ("`volume_boost`", "`unknown_volume`"),
        ]:
            with self.subTest(before=before, after=after), self.assertRaisesRegex(ValueError, "FEATURES"):
                check_baseline(features.replace(before, after, 1))
        swapped = features.replace("`photo_compare`", "`temp`").replace(
            "`next_highlight`", "`photo_compare`").replace("`temp`", "`next_highlight`")
        with self.assertRaisesRegex(ValueError, "FEATURES F08"):
            check_baseline(swapped)
        for key in ("F08", "F21", "F27", "F28"):
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, "migrated"):
                check_baseline(features.replace(f"| {key} | 移出", f"| {key} | 保留"))
        with self.assertRaisesRegex(ValueError, "disposition"):
            check_baseline(features.replace("| F01 | 保留", "| F01 | 重写"))
        check_baseline(features.replace("`toggle_pause` `seek_back`", "`seek_back` `toggle_pause`"))

    def test_exact_status_distinct_from_evidence(self):
        link = "[历史失败与修复](README.md)"
        for state in ("通过", "经审查不适用"):
            self.assertTrue(signed_off("sample", state + " " + link))
            with self.assertRaisesRegex(ValueError, "missing evidence"):
                signed_off("sample", state)
        for state in ("待验", "缺少环境", "失败", "部分通过"):
            self.assertFalse(signed_off("sample", state + " " + link))
        for result in ("通过率 0% " + link, "通过 但仍待验 " + link, "通过 " + link + " 失败",
                       "待验收", "经审查不适用范围 " + link, "通过 [记录]()", "通过 [ ](README.md)", "通过 [记录](#)"):
            with self.subTest(result=result), self.assertRaises(ValueError):
                signed_off("sample", result)

    def test_dependency_errors(self):
        features, tasks, rows = self.blank
        for before, after, error in [
            ("| M1-1 | M0-3a", "| M1-1 | M9-9z", "unknown dependency"),
            ("| M1-1 | M0-3a", "| M1-1 | M1-1a", "cycle"),
            ("| M1-1 | M0-3a", "| M1-1 | M1-2b", "cycle"),
            ("| M2-2 | M2-1a", "| M2-2 | M4-2b", "cycle"),
            ("| M5-1 | M0-4c", "| M5-1 | M0-5a", "desktop depends"),
            ("| M5-1 | M0-4c", "| M5-1 | M4-1d", "desktop depends"),
            ("| M0-5 | — | 全组 |", "| M0-5 | — | M0-4a |", "wrong scope"),
            ("| M3-2i |", "| M3-2i M3-2c |", "independent scope"),
            ("| M0-1 | — | — |", "| M0-1 | — | — |\n| M0-1a | M0-1c | — |", "early desktop"),
            ("| M5-2 | 桌面联验 |", "| M5-2 | — |", "missing desktop gate"),
            ("| M5-2c | M5-2b |", "| M5-2c | — |", "release order"),
        ]:
            with self.subTest(after=after), self.assertRaisesRegex(ValueError, error):
                check_registers(features, tasks.replace(before, after, 1), rows)
        with self.assertRaisesRegex(ValueError, "unmet prerequisites"):
            check_registers(*self.with_evidence({"M1-1a"}))

    def test_launch_scope_and_feature_rollup(self):
        features, tasks, rows = self.blank
        keys = set(re.findall(r'<a id="[^"]+"></a>\*\*(' + TASK + r")\*\*", tasks))
        graph, independent = dependency_graph(tasks, keys)
        self.assertTrue({"M0-5f", "M2-1i", "M3-2i", "M3-3e", "M4-1d", "M4-2c"} <= independent)
        self.assertTrue({"M0-1c", "M0-3e", "M0-6e", "M3-2h", "M4-2b", "M5-1e"} <= graph["M5-2a"])
        self.assertNotIn("M0-1c", graph["M0-3c"])
        desktop = keys - independent
        pending = check_registers(*self.with_evidence(desktop))
        self.assertEqual(pending["F42"], {"M4-1b", "M4-1c", "M4-1d", "M4-1e"})
        self.assertEqual(pending["F43"], {"M4-2c", "M4-2d", "M4-2e"})
        self.assertEqual({f for f, missing in pending.items() if missing}, {"F42", "F43"})
        feedback_only = check_registers(*self.with_evidence(desktop | {"M4-2e"}))
        self.assertEqual(feedback_only["F43"], {"M4-2c", "M4-2d"})
        early = check_registers(*self.with_evidence(desktop - {"M5-1c", "M5-2a", "M5-2b", "M5-2c"}))
        self.assertEqual(early["F45"], {"M5-1c"})
        self.assertFalse(pending["F45"])
        self.assertFalse(any(check_registers(*self.with_evidence(keys)).values()))
        full_features, full_tasks, full_rows = self.with_evidence(keys)
        with self.assertRaisesRegex(ValueError, "independent.*M4-2c"):
            check_registers(full_features, full_tasks, re.sub(
                r'(M4-2c \| .*?)\| 通过 ', r'\1| 经审查不适用 ', full_rows))
        for missing in ("M0-1c", "M5-1c", "M4-2b"):
            with self.subTest(missing=missing), self.assertRaisesRegex(ValueError, "unmet prerequisites"):
                check_registers(*self.with_evidence(desktop - {missing}))
        with self.assertRaisesRegex(ValueError, "wrong coverage"):
            check_registers(features, tasks, rows.replace("| 复验 F42 |", "| — |", 1))
        with self.assertRaisesRegex(ValueError, "wrong coverage"):
            check_registers(features.replace("[M5-1c](TASKS.md#m5-1c)", ""), tasks, rows)

    def test_reject_dangling_or_unearned_results(self):
        features, tasks, rows = self.blank
        key = re.search(r'^\| <a id="[^"]+"></a>(' + TASK + r") ", rows, re.M)[1]
        prefix = f'| <a id="{key.lower()}"></a>{key} '
        row = next(line for line in rows.splitlines() if line.startswith(prefix))
        for replacement, error in [("", "missing:"), (row + "\n" + row, "duplicate:"),
                                   (row.rsplit("|", 2)[0] + "| 通过 |", "missing evidence:")]:
            with self.subTest(error=error), self.assertRaisesRegex(ValueError, error):
                check_registers(features, tasks, rows.replace(row, replacement))

    def test_unverified_task_cannot_be_checked_off(self):
        features, tasks, rows = self.blank
        key = re.search(r'^- \[[ x]\] <a id="[^"]+"></a>\*\*(' + TASK + r")\*\*", tasks, re.M)[1]
        marker = f'<a id="{key.lower()}"></a>**{key}**'
        tasks = tasks.replace(f"- [ ] {marker}", f"- [x] {marker}")
        prefix = f'| <a id="{key.lower()}"></a>{key} '
        row = next(line for line in rows.splitlines() if line.startswith(prefix))
        before = row.rsplit("|", 2)[0]
        with self.assertRaisesRegex(ValueError, "status differs"):
            check_registers(features, tasks, rows.replace(row, before + "| 待验 |"))
        check_registers(features, tasks, rows.replace(row, before + "| 通过 [记录](receipt.md) |"))

    def test_link_checker_distinguishes_examples(self):
        pages = {"guide.md": "# Start\n[ok](#start)\n[bad](#gone)\n[bad](lost.md)\n~~~\n[example](absent)\n~~~"}
        errors = list(link_errors(pages, set(pages)))
        self.assertEqual(errors, ["guide.md:3 missing anchor #gone", "guide.md:4 missing target lost.md"])
