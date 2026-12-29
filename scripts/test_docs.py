"""Offline checks for Markdown links and the Iris engineering registers."""
from collections import Counter
from pathlib import Path
import posixpath
import re
import subprocess
import unittest
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[1]
TASK = r"M\d+-\d+[a-z]+"
FEATURE = r"F\d{2,}"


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


def check_registers(features, tasks, acceptance):
    """Validate relations, including link destinations, without rewriting any records."""
    def require(condition, message):
        if not condition:
            raise ValueError(message)

    assignments, checklist, results, counts = {}, {}, {}, {}
    for row in features.splitlines():
        if not row.startswith("| F"):
            continue
        cells = [x.strip() for x in row.strip("|").split("|")]
        key = cells[0]
        require(len(cells) == 6 and re.fullmatch(FEATURE, key), f"FEATURES malformed: {key}")
        link = re.search(r"\[(" + TASK + r")\]\(TASKS.md#([^)]+)\)", cells[3])
        require(link and link[1].lower() == link[2] and link[1].split("-")[0] == cells[2]
                and f'id="{key.lower()}"' in cells[3], f"FEATURES wrong task: {key}")
        require(key not in assignments, f"FEATURES duplicate: {key}")
        assignments[key] = link[1]
    require({f"F{i:02}" for i in range(1, 46)} <= assignments.keys(), "FEATURES missing baseline ID")

    group = None
    for row in tasks.splitlines():
        if match := re.match(r"^\| \[(M\d+)\].*?\|[^|]*\|\s*(\d+)\s*\|", row):
            require(match[1] not in counts, f"TASKS duplicate stage: {match[1]}")
            counts[match[1]] = int(match[2])
        if re.match(r"^### M\d+-\d+ ", row):
            group = row.split()[1]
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
    require(set(assignments.values()) <= checklist.keys(), "FEATURES unknown task")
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
        require(cells[1] == (" ".join(covered) or "—"), f"ACCEPTANCE wrong coverage: {key}")
        result = cells[-1]
        require(re.match(r"^(待验|失败|缺少环境|部分通过|通过|经审查不适用)", result),
                f"ACCEPTANCE invalid status: {key}")
        closed = result.startswith(("通过", "经审查不适用"))
        if closed:
            require(re.search(r"\[[^\]]+\]\([^)]+\)", result)
                    and not re.search("待验|失败|缺少环境|部分通过", result), f"ACCEPTANCE missing evidence: {key}")
        require(closed == done, f"ACCEPTANCE status differs from TASKS: {key}")
        results[key] = result
    require(checklist.keys() == results.keys(), f"ACCEPTANCE missing: {sorted(checklist.keys() - results.keys())}")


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

    def test_local_links(self):
        self.assertEqual(list(link_errors(self.pages, self.files)), [])

    def test_workflow_inventory(self):
        page = self.pages["docs/AUTOMATION.md"]
        for path in sorted(self.files):
            if path.startswith(".github/workflows/") and path.endswith((".yml", ".yaml")):
                self.assertIn(f"](../{path})", page, f"Document the trigger and scope of {path}")

    def test_registers(self):
        check_registers(*self.registers)

    def test_reject_dangling_or_unearned_results(self):
        features, tasks, rows = self.registers
        key = re.search(r'^\| <a id="[^"]+"></a>(' + TASK + r") ", rows, re.M)[1]
        prefix = f'| <a id="{key.lower()}"></a>{key} '
        row = next(line for line in rows.splitlines() if line.startswith(prefix))
        for replacement, error in [("", "missing:"), (row + "\n" + row, "duplicate:"),
                                   (row.rsplit("|", 2)[0] + "| 通过 |", "missing evidence:")]:
            with self.subTest(error=error), self.assertRaisesRegex(ValueError, error):
                check_registers(features, tasks, rows.replace(row, replacement))

    def test_unverified_task_cannot_be_checked_off(self):
        features, tasks, rows = self.registers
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
