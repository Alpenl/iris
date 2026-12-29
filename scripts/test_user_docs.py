"""Offline maintenance checks for the two release guides and PR evidence prompts."""
import json
from pathlib import Path
import re
import subprocess
import tomllib
import unittest

if __package__:
    from .docs_baseline import pin_author_links
else:
    from docs_baseline import pin_author_links


ROOT = Path(__file__).resolve().parents[1]
GUIDES = ("README.md", "README.zh-CN.md")


def read(path):
    return (ROOT / path).read_text(encoding="utf-8")


BASELINE = json.loads(read("scripts/fixtures/iris-next-baseline.json"))
GUIDE = BASELINE["guide"]


def guide_facts(get):
    registry = json.loads(get("examples/registry.json"))
    entries = registry["entries"]
    return {
        "player": tomllib.loads(get("Cargo.toml"))["workspace"]["package"]["version"],
        "crates": {name: tomllib.loads(get(f"crates/{name}/Cargo.toml"))["package"]["version"]
                   for name in ("iris-api", "iris-plugin-sdk")},
        "schema": registry["schema_version"],
        "apis": sorted({entry["api_version"] for entry in entries}),
        "independent": sorted(e["github_spec"] for e in entries if not e["github_spec"].startswith("iris-plugins/")),
        "bundled": sorted(p["id"] for p in json.loads(get("Resources/Plugins/index.json"))["packages"]),
    }


def check_sources(page):
    """Check the entire list, including any added or redirected source."""
    player = GUIDE["player"]
    allowed = {("用户", player, lang, name) for name, lang in (
        ("README.md", "en"), ("README.zh-CN.md", "zh-CN"), ("CHANGELOG.md", "en"),
        ("SECURITY.md", "zh-CN"), ("SECURITY.md", "en"))}
    for name, version in GUIDE["crates"].items():
        allowed.add(("作者", version, "en", f"crates/{name}/README.md"))
    header = "| 受众 | 版本 | 语言 | 候选源 |\n| --- | --- | --- | --- |"
    if page.count(header) != 1:
        raise ValueError("missing or duplicate publication inventory")
    for line in page.split(header)[1].strip().split("\n\n")[0].splitlines():
        row = re.fullmatch(r"\| (\S+) \| (\S+) \| (\S+) \| \[[^|\]]+\]\(\.\./([^()|\s]+)\) \|", line)
        if not row or row.groups() not in allowed:
            raise ValueError(f"unapproved publication source: {line}")
        path = ROOT / row[4]
        if not path.is_file() or path.resolve() != path:
            raise ValueError(f"redirected publication source: {path}")
        allowed.remove(row.groups())
    if allowed:
        raise ValueError(f"incomplete publication inventory: {sorted(allowed)}")


def release_checks():
    """Read expected versions and origins from the packages, never from the other translation."""
    source, player = BASELINE["source"], GUIDE["player"]
    yield "release", re.escape(f"[Iris {player}](https://github.com/Alpenl/iris/tree/{source})")
    for crate, version in GUIDE["crates"].items():
        yield crate, rf"(?m)^├── {crate}/[^\n\d]*{re.escape(version)}\b"
    yield "schema", rf"(?m)^├── registry\.json .*schema_version = {GUIDE['schema']}\b"
    for version in GUIDE["apis"]:
        yield f"API {version}", rf"(?m)^├── registry\.json .*api_version\b.*\b{re.escape(version)}\b"
    independent = GUIDE["independent"]
    if not independent:
        raise ValueError("Recheck the documented independent source against examples/registry.json")
    yield "source", (r"\]\(examples/registry\.json\).*\]\(https://github\.com/iris-plugins\)"
                     r".*\]\(https://github\.com/(?:" + "|".join(map(re.escape, independent)) + r")\)")
    for package in GUIDE["bundled"]:
        yield package, rf"(?:bundled|随附).*{re.escape(package)}\b"


def problems(name, text):
    # Keep permission wording tied to the install path. These phrases describe
    # the released host's official.rs bootstrap, not the Next product policy.
    if name == "README.md":
        manual = r"manual installs.*confirm .*permissions"
        bundled = r"On first install, Iris automatically grants all declared permissions .*bundled"
        upgrade = r"Updates that add permissions require your approval"
    else:
        manual = r"手动安装.*确认.*权限"
        bundled = r"首次安装随附.*Iris 会自动授予.*声明的全部权限"
        upgrade = r"更新.*新增权限.*确认"
    checks = [*release_checks(), ("manual", manual), ("first install", bundled), ("upgrade", upgrade)]
    return [label for label, pattern in checks if not re.search(pattern, text)]


class UserDocumentationTests(unittest.TestCase):
    def test_guide_is_bound_to_its_source_not_a_future_candidate(self):
        source = BASELINE["source"]
        self.assertRegex(source, "^[0-9a-f]{40}$")
        # Shallow CI clones still validate the guides against the frozen facts.
        if subprocess.run(["git", "cat-file", "-e", source], cwd=ROOT, stderr=subprocess.DEVNULL).returncode == 0:
            def original(path):
                return subprocess.check_output(["git", "show", f"{source}:{path}"], cwd=ROOT).decode()
            self.assertEqual(guide_facts(original), GUIDE)
        self.assertIn(f"## [v{GUIDE['player']}]", read("CHANGELOG.md"))

    def test_audience_version_and_language(self):
        page = read("docs/GOVERNANCE.md")
        check_sources(page)
        row, = [line for line in page.splitlines() if line.startswith("| 用户 |") and "README.zh-CN.md" in line]
        for bad in (row.replace("zh-CN |", "en |"), row.replace("0.0.67", "Next"),
                    row.replace("用户", "作者"), row.replace("README.zh-CN.md)", "docs/TASKS.md)"),
                    row.replace("README.zh-CN.md)", "private/evidence.md)"), row + "\n" + row, ""):
            with self.subTest(row=bad), self.assertRaises(ValueError):
                check_sources(page.replace(row, bad))

    def test_export_author_references_from_fixed_sources(self):
        sha = BASELINE["source"]
        for name in GUIDE["crates"]:
            text = read(f"crates/{name}/README.md")
            export = pin_author_links(text, sha)
            self.assertNotRegex(export, r"github\.com/Alpenl/iris/(blob|tree)/main/")
            self.assertIn(f"/blob/{sha}/", export)
            self.assertEqual(export, pin_author_links(export, sha))
            with self.assertRaisesRegex(ValueError, "revision"):
                pin_author_links(export.replace(sha, "other-branch", 1), sha)
        with self.assertRaises(ValueError):
            pin_author_links("content", "main")

    def test_decision_index(self):
        index = read("docs/DECISIONS.md").split("## 旧版决策档案")[0]
        pages = list((ROOT / "docs/decisions").glob("[0-9][0-9][0-9][0-9]-*.md"))
        self.assertGreaterEqual(len(pages), 6)
        self.assertEqual(len({p.name[:4] for p in pages}), len(pages))
        for path in pages:
            self.assertIn(f"](decisions/{path.name})", index)

    def test_release_guides(self):
        for name in GUIDES:
            with self.subTest(name=name):
                self.assertEqual(problems(name, read(name)), [])

    def test_drift_in_either_translation(self):
        for name in GUIDES:
            text = read(name)
            for label, before, after in [
                ("release", "Iris 0.0.67", "Iris Next"),
                ("iris-api", "0.0.9", "0.1.5"),
                ("iris-plugin-sdk", "0.0.9", "0.1.0"),
                ("schema", "schema_version = 2", "schema_version = 1"),
                ("API 0.0.9", "api_version = 0.0.3 / 0.0.9", "api_version = 0.0.3"),
                ("source", "github.com/leesing/", "github.com/iris-plugins/"),
                ("manual", "manual installs" if name == "README.md" else "手动安装", ""),
                ("first install", "automatically grants" if name == "README.md" else "自动授予", ""),
                ("upgrade", "add permissions" if name == "README.md" else "新增权限", ""),
            ]:
                with self.subTest(name=name, label=label):
                    if label in ("iris-api", "iris-plugin-sdk"):
                        line = next(line for line in text.splitlines() if f"{label}/ " in line)
                        changed = text.replace(line, line.replace(before, after))
                    else:
                        changed = text.replace(before, after, 1)
                    self.assertNotEqual(text, changed)
                    self.assertEqual(problems(name, changed), [label])

    def test_pr_template(self):
        template = read(".github/pull_request_template.md")
        for prompt in ("变更类别", "读者", "适用版本", "验收", "被测提交", "证据", "回退"):
            with self.subTest(prompt=prompt):
                self.assertIn(prompt, template)
