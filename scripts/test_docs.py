"""Offline checks for Markdown links and the Iris engineering registers."""
from pathlib import Path
import posixpath
import re
import subprocess
import unittest
from urllib.parse import unquote

if __package__:
    from .iris_tasks import (TASK, check_baseline, check_scenarios, dependency_graph, read_registers, signed_off)
else:
    from iris_tasks import (TASK, check_baseline, check_scenarios, dependency_graph, read_registers, signed_off)

ROOT = Path(__file__).resolve().parents[1]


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


def check_registers(*args):
    return read_registers(*args)[0]


def check_skills(pages):
    """Keep the four local entry points discoverable without installing a YAML parser."""
    for role in ("task", "fix", "review", "handoff"):
        name = f"iris-{role}"
        path = f".agents/skills/{name}/SKILL.md"
        for index, prefix in (("AGENTS.md", ""), ("docs/HARNESS.md", "../")):
            if f"]({prefix}{path})" not in pages[index]:
                raise ValueError(f"{index}: missing skill link {name}")
        header, sep, _ = pages.get(path, "").partition("\n---\n")
        if not (sep and header.startswith("---\n") and f"name: {name}" in header.splitlines()
                and re.search(r"(?m)^description: +\S", header)):
            raise ValueError(f"{path}: missing or invalid skill metadata")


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

    def test_skill_discovery(self):
        check_skills(self.pages)
        path = ".agents/skills/iris-fix/SKILL.md"
        for source, before in ((path, "name: iris-fix"), (path, "description:"),
                               ("AGENTS.md", path), ("docs/HARNESS.md", path)):
            with self.subTest(source=source, before=before), self.assertRaisesRegex(ValueError, "skill"):
                check_skills(self.pages | {source: self.pages[source].replace(before, "missing")})

    def test_workflow_inventory(self):
        page = self.pages["docs/AUTOMATION.md"]
        for path in sorted(self.files):
            if path.startswith(".github/workflows/") and path.endswith((".yml", ".yaml")):
                self.assertIn(f"](../{path})", page, f"Document the trigger and scope of {path}")

    def test_rewrite_and_merge_queue_checks(self):
        for workflow in ("documentation", "check", "release-policy"):
            text = (ROOT / f".github/workflows/{workflow}.yml").read_text(encoding="utf-8")
            triggers = text.split("permissions:", 1)[0]
            self.assertIn("  merge_group:\n    types: [checks_requested]", triggers)
            if workflow != "release-policy":
                self.assertRegex(triggers, r"  push:\n    branches: \[.*codex/iris-next.*\]")
            if workflow == "documentation":
                for suite in ("test_docs", "test_iris_tasks"):
                    self.assertIn(f"--python-unit-suite scripts/{suite}.py", text)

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
            (" [M3-2j](ACCEPTANCE.md#m3-2j)", ""),
        ]:
            with self.subTest(after=after), self.assertRaisesRegex(ValueError, "scenario"):
                check_scenarios(page.replace(before, after, 1), desktop)

    def test_sdk_freeze_requires_the_independent_plugin(self):
        features, tasks, rows = self.blank
        for owner, predecessor in (("M3-2h", "M3-2j"), ("M3-2j", "M3-1g")):
            row = next(line for line in tasks.splitlines() if line.startswith(f"| {owner} |"))
            changed = tasks.replace(row, row.replace(" " + predecessor, ""))
            with self.subTest(owner=owner), self.assertRaisesRegex(ValueError, "SDK"):
                check_registers(features, changed, rows)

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
            ("| M3-2i M3-2k M3-2l |", "| M3-2i M3-2k M3-2l M3-2c |", "independent scope"),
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
