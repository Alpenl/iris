"""Offline checks for Markdown and HTML links and the Iris engineering registers."""
from html import unescape
from html.parser import HTMLParser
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


class HTMLReferences(HTMLParser):
    def __init__(self):
        super().__init__()
        self.ids = set()
        self.links = []

    def handle_starttag(self, tag, attrs):
        for key, value in attrs:
            if not value:
                continue
            if key == "id" or (tag, key) == ("a", "name"):
                self.ids.add(value)
            if (tag, key) in {("img", "src"), ("a", "href")}:
                self.links.append((self.getpos()[0], value.strip()))


def references(text, *, markdown):
    """Check the repository's inline Markdown subset and literal HTML."""
    page = HTMLReferences()
    if markdown:
        # Preserve source line numbers for multiline tags and links after examples.
        lines = [""] * len(text.splitlines())
        for number, line in prose(text):
            lines[number - 1] = line
        text = "\n".join(lines)
        text = re.sub(r"<!--.*?-->|<(pre|code)\b[^>]*>.*?</\1>",
                      lambda m: "\n" * m[0].count("\n"), text, flags=re.S | re.I)
        lines = text.splitlines()
        for number, line in enumerate(lines, 1):
            heading = re.match(r"^ {0,3}#{1,6}\s+(.+)", line)
            if heading:
                title = re.sub(r"\[(.*?)\]\(.*?\)", r"\1", heading[1])
                title = re.sub(r"<[^>]*>", "", title)
                title = re.sub(r"\s+#+\s*$", "", title).strip().lower()
                slug = re.sub(r"[^\w -]", "", unescape(title)).replace(" ", "-")
                name = slug
                i = 0
                while name in page.ids:
                    i += 1
                    name = f"{slug}-{i}"
                page.ids.add(name)
            line = re.sub(r"(\x60+).*?\1", "", line)
            lines[number - 1] = line
            for dest in re.findall(r"""\]\(\s*(<[^>]+>|[^\s()]+)(?:\s+["'][^"']*["'])?\s*\)""", line):
                page.links.append((number, unescape(dest.strip("<>"))))
        text = "\n".join(lines)
    page.feed(text)
    page.close()
    return page


def link_errors(pages, files):
    refs = {path: references(text, markdown=path.endswith(".md")) for path, text in pages.items()}
    counts = {}
    for page, refs_for_page in refs.items():
        for number, dest in sorted(refs_for_page.links, key=lambda item: item[0]):
            if re.match(r"^(?:[A-Za-z][A-Za-z0-9+.-]*:|//)", dest):
                continue
            rel, _, fragment = dest.partition("#")
            rel, fragment = unquote(rel.partition("?")[0]), unquote(fragment)
            target = posixpath.normpath(posixpath.join(posixpath.dirname(page), rel)) if rel else page
            if target not in files:
                yield f"{page}:{number} missing target {dest}"
                continue
            if not fragment or (target in refs and fragment in refs[target].ids):
                continue
            lines = re.fullmatch(r"L(\d+)(?:-L(\d+))?", fragment)
            if lines:
                if target not in counts:
                    if target in pages:
                        counts[target] = len(pages[target].splitlines())
                    else:
                        # Open only tracked destinations. Directories have no source lines.
                        try:
                            with (ROOT / target).open(encoding="utf-8") as source:
                                counts[target] = sum(1 for _ in source)
                        except (OSError, UnicodeError):
                            counts[target] = 0
                if 1 <= int(lines[1]) <= int(lines[2] or lines[1]) <= counts[target]:
                    continue
            elif target not in refs:
                continue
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
            if name.endswith((".md", ".html", ".htm")):
                cls.pages[name] = path.read_text(encoding="utf-8")
        cls.files.update(parent.as_posix() for f in list(cls.files) for parent in Path(f).parents)
        cls.registers = tuple(cls.pages[f"docs/{key}.md"] for key in ("FEATURES", "TASKS", "ACCEPTANCE"))
        # Simulations must still work after the real project starts signing off rows.
        features, tasks, acceptance = cls.registers
        cls.task_keys = set(re.findall(r'<a id="[^"]+"></a>\*\*(' + TASK + r")\*\*", tasks))
        cls.blank = (features, tasks.replace("- [x] <a ", "- [ ] <a "), re.sub(
            r'(?m)^(\| <a id="m.*\|) [^|]* \|$', r"\1 待验 |", acceptance))

    def with_evidence(self, keys):
        features, tasks, rows = self.blank
        for key in keys:
            marker = f'<a id="{key.lower()}"></a>'
            tasks = tasks.replace("- [ ] " + marker, "- [x] " + marker)
            prefix = "| " + marker
            record = next(line for line in rows.splitlines() if line.startswith(prefix))
            rows = rows.replace(record, record.replace("待验 |", f"通过 [历史失败与修复](records/{key}/{'a'*64}.json) |"))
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
                self.assertRegex(text, r"(?m)^ +fetch-depth: 0$")
                self.assertIn("run: python3 -B scripts/dev.py evidence audit", text)
                for suite in ("test_docs", "test_iris_tasks", "test_iris_governance", "test_iris_evidence", "test_user_docs"):
                    self.assertIn(f"--python-unit-suite scripts/{suite}.py", text)

    def test_registers(self):
        check_registers(*self.registers)

    def test_architecture_scenarios(self):
        page = self.pages["docs/ARCHITECTURE-ACCEPTANCE.md"]
        tasks = self.registers[1]
        keys = self.task_keys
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
        with self.assertRaisesRegex(ValueError, "F26"):
            check_baseline(features.replace("| F26 | 重写", "| F26 | 保留"))
        check_baseline(features.replace("`toggle_pause` `seek_back`", "`seek_back` `toggle_pause`"))

    def test_exact_status_distinct_from_evidence(self):
        link = "[历史失败与修复](README.md)"
        self.assertTrue(signed_off("sample", "通过 " + link))
        with self.assertRaisesRegex(ValueError, "missing evidence"):
            signed_off("sample", "通过")
        with self.assertRaisesRegex(ValueError, "invalid status"):
            signed_off("sample", "经审查不适用 " + link)
        for state in ("待验", "缺少环境", "失败", "部分通过"):
            self.assertFalse(signed_off("sample", state + " " + link))
        for result in ("通过率 0% " + link, "通过 但仍待验 " + link, "通过 " + link + " 失败",
                       "待验收", "经审查不适用范围 " + link, "通过 [记录]()", "通过 [ ](README.md)", "通过 [记录](#)"):
            with self.subTest(result=result), self.assertRaises(ValueError):
                signed_off("sample", result)

    def test_dependency_errors(self):
        features, tasks, rows = self.blank
        for before, after, error in [
            ("| M0-3 | — |", "| M0-3 | M0-1a |", "waits for legacy install"),
            ("| M0-6 | — |", "| M0-6 | M0-2b |", "waits for legacy install"),
            ("| M1-1 | M0-3a", "| M1-1 | M0-1d M0-3a", "waits for legacy install"),
            ("| M1-1 | M0-3a", "| M1-1 | M9-9z", "unknown dependency"),
            ("| M1-1 | M0-3a", "| M1-1 | M1-1a", "cycle"),
            ("| M1-1 | M0-3a", "| M1-1 | M1-2b", "cycle"),
            ("| M2-2 | M2-1a", "| M2-2 | M4-2b", "cycle"),
            ("| M5-1 | M0-4c", "| M5-1 | M0-5a", "desktop depends"),
            ("| M5-1 | M0-4c", "| M5-1 | M4-1d", "desktop depends"),
            ("| M0-5 | — | 全组 |", "| M0-5 | — | M0-4a |", "wrong scope"),
            ("| M3-2f M3-2i M3-2k M3-2l M3-2m |", "| M3-2f M3-2i M3-2k M3-2l M3-2m M3-2c |", "independent scope"),
            ("| M0-1 | — | — |", "| M0-1 | — | — |\n| M0-1a | M0-1c | — |", "early desktop"),
            ("| M5-2 | 桌面联验 |", "| M5-2 | — |", "missing desktop gate"),
            ("| M5-2c | M5-2b |", "| M5-2c | — |", "release order"),
        ]:
            with self.subTest(after=after), self.assertRaisesRegex(ValueError, error):
                check_registers(features, tasks.replace(before, after, 1), rows)
        with self.assertRaisesRegex(ValueError, "unmet prerequisites"):
            check_registers(*self.with_evidence({"M1-1a"}))

    def test_native_work_without_legacy_artifacts(self):
        keys = self.task_keys
        early = {k for k in keys if k.startswith(("M0-3", "M0-6", "M1-1"))} - {"M0-6d"}
        check_registers(*self.with_evidence(early | {"M0-2c"}))
        for task in ("M0-1b", "M0-1d", "M0-2a", "M0-2b", "M1-2a"):
            with self.subTest(task=task), self.assertRaisesRegex(ValueError, "unmet prerequisites"):
                check_registers(*self.with_evidence(early | {task}))

    def test_actual_consumers_must_run_before_signoff(self):
        keys = self.task_keys
        base = {k for k in keys if k.startswith(("M0-", "M1-"))}
        data = {k for k in keys if k.startswith("M2-1")}
        check_registers(*self.with_evidence(base | (data - {"M2-1a", "M2-1f", "M2-1j"})))
        for missing, added in (({"M2-1a", "M2-1f"}, set()), (set(), {"M2-2g"}), (set(), {"M2-2i"})):
            with self.subTest(missing=missing, added=added), self.assertRaisesRegex(ValueError, "unmet prerequisites"):
                check_registers(*self.with_evidence(base | (data - missing) | added))

    def test_launch_scope_and_feature_rollup(self):
        features, tasks, rows = self.blank
        keys = self.task_keys
        graph, independent = dependency_graph(tasks, keys)
        self.assertTrue({"M0-5f", "M0-6d", "M2-1i", "M3-2i", "M3-3e", "M4-1d", "M4-2c"} <= independent)
        self.assertTrue({"M0-1c", "M0-3e", "M0-6e", "M3-2h", "M4-2b", "M5-1e"} <= graph["M5-2a"])
        self.assertNotIn("M2-1i", graph["M5-2a"])
        self.assertNotIn("M0-1c", graph["M0-3c"])
        desktop = keys - independent
        pending = check_registers(*self.with_evidence(desktop))
        with self.assertRaisesRegex(ValueError, "unmet prerequisites"):
            check_registers(*self.with_evidence(desktop | {"M3-2m"}))
        check_registers(*self.with_evidence(desktop | {"M0-6d", "M3-2m"}))
        self.assertEqual(pending["F23"], {"M2-1i"})
        self.assertEqual(pending["F42"], {"M4-1b", "M4-1c", "M4-1d", "M4-1e"})
        self.assertEqual(pending["F43"], {"M4-2c", "M4-2d", "M4-2e", "M4-2f"})
        self.assertEqual({f for f, missing in pending.items() if missing}, {"F23", "F28", "F42", "F43"})
        feedback_only = check_registers(*self.with_evidence(desktop | {"M4-2e"}))
        self.assertEqual(feedback_only["F43"], {"M4-2c", "M4-2d", "M4-2f"})
        self.assertEqual(pending["F28"], {"M3-2f"})
        with self.assertRaisesRegex(ValueError, "unmet prerequisites"):
            check_registers(*self.with_evidence(desktop | {"M4-2f"}))
        early = check_registers(*self.with_evidence(desktop - {"M5-1c", "M5-1j", "M5-2a", "M5-2b", "M5-2c"}))
        self.assertEqual(early["F45"], {"M5-1c", "M5-1j"})
        self.assertFalse(pending["F45"])
        self.assertFalse(any(check_registers(*self.with_evidence(keys)).values()))
        full_features, full_tasks, full_rows = self.with_evidence(keys)
        with self.assertRaisesRegex(ValueError, "invalid status.*M4-2c"):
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
        check_registers(features, tasks, rows.replace(row, before + f"| 通过 [记录](records/{key}/{'b'*64}.json) |"))

    def test_link_checker_distinguishes_examples(self):
        pages = {"guide.md": "# Start\n[ok](#start)\n[bad](#gone)\n[bad](lost.md)\n~~~\n[example](absent)\n~~~"}
        errors = list(link_errors(pages, set(pages)))
        self.assertEqual(errors, ["guide.md:3 missing anchor #gone", "guide.md:4 missing target lost.md"])

    def test_html_and_markdown_references(self):
        pages = {
            "docs/page.md": (
                "# Run `iris`\n# Run `iris`\n"
                "<a href='#run-iris-1'>duplicate</a>\n"
                "<img alt='ok'\n  SRC='../images/a%20b.png?raw=1'>\n"
                '<img src="gone.png">\n'
                '<a class="doc" href="demo.html#section">demo</a>\n'
                "[missing](demo.html#absent)\n"
                "<span id='manual'></span>\n"
                '<a class="doc" name="previous"></a>\n'
                "[ok](#manual) [ok](#previous) [ok](#run-iris)\n"
                "[broken](#not-here)\n"
                "<!-- <a id='not-here'></a><img src='comment.png'> -->\n"
                "`<img src='example.png'>` [site](//example.org/logo)\n"
                "<img src='https://example.org/logo'> <img src='//example.org/logo'>\n"
                "~~~html\n<img src='fence.png'>\n~~~"
            ),
            "docs/demo.html": (
                "<h1 id='section'>Demo</h1>\n"
                "<a href='page.md#manual'>ok</a>\n"
                "<a href='page.md#missing'>bad</a>\n"
                "<img src='../images/missing.png'>"
            ),
        }
        self.assertEqual(list(link_errors(pages, set(pages) | {"images/a b.png"})), [
            "docs/page.md:6 missing target gone.png",
            "docs/page.md:8 missing anchor demo.html#absent",
            "docs/page.md:12 missing anchor #not-here",
            "docs/demo.html:3 missing anchor page.md#missing",
            "docs/demo.html:4 missing target ../images/missing.png",
        ])

    def test_line_links_to_tracked_source(self):
        name = "Cargo.toml"
        last = len((ROOT / name).read_text(encoding="utf-8").splitlines())
        links = ["L1", f"L1-L{last}", f"L{last}", "L0", "L2-L1", f"L{last + 1}", f"L1-L{last + 1}"]
        page = "\n".join(f"[source]({name}#{fragment})" for fragment in links)
        self.assertEqual(list(link_errors({"guide.md": page}, {"guide.md", name})), [
            f"guide.md:{number} missing anchor {name}#{fragment}"
            for number, fragment in enumerate(links[3:], 4)
        ])


if __name__ == "__main__":
    unittest.main()
