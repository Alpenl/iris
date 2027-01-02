"""Offline maintenance checks for the two release guides and PR evidence prompts."""
import json
import os
from pathlib import Path
import re
import subprocess
import tomllib
import unittest
from unittest.mock import patch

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


# Paired facts from the released guides at BASELINE["source"]. In 0.0.67
# telemetry defaults on *only* with a configured service. The Next policy,
# hosted sync and feedback plans are not the approved text for this release.
# Match each condition with its outcome and each limit with its own subject.
ACCOUNT_FACTS = (
    ("guest access", "Playback and public plugins work without signing in.",
     "播放和安装公开插件都无需登录。"),
    ("account linking", "sign in with Google or GitHub in your browser. "
     "You can link the other account and use either one next time.",
     "可以通过系统浏览器登录 Google 或 GitHub，并主动绑定另一个账号。"),
    ("private repositories", "Install plugins from stable releases in private repositories "
     "you own or in organizations you belong to. "
     "Only repositories authorized for the GitHub App are included.",
     "选择允许 Iris 读取的个人或所属组织的私有仓库，"),
    ("telemetry default", "Builds configured with the online service enable telemetry by default.",
     "配置了在线服务的构建默认开启遥测。"),
    ("error control", "Turn it off on the same page or disable error reporting separately.",
     "可在同一页关闭全部遥测，或只关闭错误上报。"),
    ("restricted reporting", "Privacy mode and Safe Mode pause reporting.",
     "隐私模式和安全模式会暂停上报。"),
    ("active installations", "A random installation ID helps count active installations separately from accounts.",
     "不关联登录账号。"),
    ("usage fields", "Reports include app version, OS and CPU architecture.",
     "使用统计按随机安装标识去重，包含应用版本、系统和处理器架构，"),
    ("first report", "Iris waits at least 60 seconds before sending.", "首次上报至少等 60 秒，"),
    ("statistics retention", "Statistics are retained for 30 days.", "统计保留 30 天。"),
    ("error fields", "Automatic error summaries contain only known event types, codes and counts.",
     "错误摘要只含预定义的错误类型、代码和次数。"),
    ("manual diagnostics", "you can send the last 32 sanitized errors from this session "
     "and share the report ID with a maintainer.",
     "排查具体问题时可手动发送本次运行最近 32 条脱敏错误记录，将报告编号提供给维护者。"),
    ("report retention", "Reports expire after seven days.", "报告保留 7 天。"),
    ("excluded data", "Neither option uploads raw logs, media paths, URLs or credentials.",
     "两种方式均不上传日志原文、媒体路径、播放地址或凭据。"),
    ("offline access", "Without a configured endpoint, Iris keeps local features available "
     "and sends no sign-in or telemetry requests.",
     "未配置服务地址的构建保留本地功能，不会发起登录或遥测请求。"),
)


def privacy_problems(name, text):
    """Check visible claims in their own section, even in a shallow checkout."""
    en = name == "README.md"
    # Ignore non-displayed examples. Allow emphasis and soft wrapping but do
    # not let a comment, a code sample or an unrelated section count as copy.
    text = re.sub(r"(?ms)<!--.*?(?:-->|\Z)|^```.*?^```[^\n]*|~~.*?~~", "", text)
    sections = re.split(r"(?m)^##[ \t]+([^\n]+)$", text)

    def prose(value):
        line = " ".join(value.replace("**", "").casefold().split())
        return re.sub(r"(?<=[\u4e00-\u9fff]) (?=[\u4e00-\u9fff])", "", line)

    missing = []
    for heading, facts in (
        ("Accounts and diagnostics" if en else "账号与诊断", ACCOUNT_FACTS),
        ("Features" if en else "功能", (
            ("original media", "Iris never modifies your media.", "不改动你的媒体文件。"),
            ("private history", "Privacy mode stops recording history, passwords stay in the system keychain,",
             "隐私模式不记录历史，密码存在系统凭据库，"),
        )),
        ("First steps" if en else "开始使用", (
            ("private details", "Private mode hides both actions.", "隐私模式下隐藏这两个入口。"),
            ("private activity", "Privacy mode hides marks and disables editing, photo copying and batch export.",
             "隐私模式会隐藏标记，停用标记编辑、复制照片和批量导出。"),
            ("private comparison", "Comparison requires two supported photos from the same local folder with privacy mode off.",
             "请在非隐私模式下选择同一文件夹中受支持的两张本地照片。"),
        )),
        ("Get help and take part" if en else "求助与参与", (
            ("security reports", "Security problems: report them privately, see [SECURITY.md](SECURITY.md)",
             "安全漏洞：请私下报告，见 [SECURITY.md](SECURITY.md)"),
        )),
    ):
        bodies = [body for title, body in zip(sections[1::2], sections[2::2], strict=True)
                  if title.strip() == heading]
        if len(bodies) != 1:
            missing.append(heading)
            continue
        body = prose(bodies[0])
        for label, english, chinese in facts:
            claim = prose(english if en else chinese)
            if len(re.findall(r"(?:^|[.,!?:。，！？：-]\s*)" + re.escape(claim), body)) != 1:
                missing.append(label)

    # A missing or changed clause already has a specific diagnostic. Only
    # subtract the reviewed text when every required clause was actually found.
    if missing:
        return missing

    # Preserving the original sentence cannot excuse a second, contradictory
    # default elsewhere. Review new service claims, not e.g. audio/video sync.
    unlinked = re.sub(r"\]\([^()\n]*\)", "]", text)
    remaining = "\n".join(prose(block) for block in re.split(r"\n\s*\n", unlinked))
    for _, english, chinese in ACCOUNT_FACTS:
        remaining = remaining.replace(prose(english if en else chinese), "", 1)
    for sentence in re.split(r"[.!?。！？\n]", remaining):
        reporting = re.search(r"\b(?:telemetry|error reporting|usage statistics|automatic error summaries)\b"
                              r"|遥测|使用统计|错误上报|自动错误摘要", sentence)
        sync = re.search(r"\bsync(?:s|ed|ing|hronization)?\b|同步", sentence)
        data = re.search(r"\b(?:cloud|accounts?|profiles?|history|data|devices?|library|bookmarks?|progress|sign(?:ing)?[ -]in)\b"
                         r"|云|账号|账户|资料|历史|设备|收藏|书签|进度|登录", sentence)
        feedback = re.search(r"\bfeedback\b|反馈", sentence)
        policy = re.search(r"\b(?:default|automatic(?:ally)?|always|enabled|disabled|sent|uploaded|requires?)\b"
                           r"|默认|自动|开启|关闭|上传|发送|必须|需要|登录", sentence)
        general_sync = re.match(r"\W*(?:sync\b|同步|默认同步)", sentence)
        if reporting or (policy and (feedback or general_sync or (sync and data))):
            missing.append("unreviewed privacy claim")
            break
    return missing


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
    return [label for label, pattern in checks if not re.search(pattern, text)] + privacy_problems(name, text)


def check_author_reference(crate, expected_version, readme, cargo_toml):
    """Reject author READMEs whose crate Cargo.toml version drifted from the published guide."""
    actual = tomllib.loads(cargo_toml)["package"]["version"]
    if actual != expected_version:
        raise ValueError(f"{crate} version drift: expected {expected_version}, got {actual}")
    if expected_version not in readme:
        raise ValueError(f"{crate} README does not mention published version {expected_version}")


def _clean_git_env():
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env["GIT_NO_LAZY_FETCH"] = "1"
    return env


def _git_output(root, *args):
    return subprocess.run(
        ["git", "--no-replace-objects", *args],
        cwd=root,
        env=_clean_git_env(),
        capture_output=True,
        text=True,
    )


def _frozen_source_present_or_shallow(root, source):
    """Return True when `source` exists locally, False only in a true shallow clone.

    A missing or tampered source commit in a full-history checkout raises
    AssertionError instead of silently skipping verification.
    """
    exists = _git_output(root, "cat-file", "-e", f"{source}^{{commit}}")
    if exists.returncode == 0:
        return True
    shallow = _git_output(root, "rev-parse", "--is-shallow-repository")
    if shallow.returncode == 0 and shallow.stdout.strip() == "true":
        return False
    raise AssertionError(
        f"frozen source commit {source} is missing in non-shallow checkout "
        f"(cat-file rc={exists.returncode}, shallow={shallow.stdout.strip()!r})"
    )


class UserDocumentationTests(unittest.TestCase):
    def test_guide_is_bound_to_its_source_not_a_future_candidate(self):
        source = BASELINE["source"]
        self.assertRegex(source, "^[0-9a-f]{40}$")
        self.assertIn(f"## [v{GUIDE['player']}]", read("CHANGELOG.md"))

    def test_frozen_source_commit_matches_guide_facts_and_privacy(self):
        source = BASELINE["source"]
        self.assertRegex(source, "^[0-9a-f]{40}$")
        if not _frozen_source_present_or_shallow(ROOT, source):
            self.skipTest(f"shallow checkout omits frozen commit {source}")

        def original(path):
            return subprocess.check_output(
                ["git", "--no-replace-objects", "show", f"{source}:{path}"],
                cwd=ROOT,
                env=_clean_git_env(),
            ).decode()

        self.assertEqual(guide_facts(original), GUIDE)
        for name in GUIDES:
            with self.subTest(source=source, name=name):
                self.assertEqual(privacy_problems(name, original(name)), [])

    def test_missing_source_commit_fails_closed_on_non_shallow_checkout(self):
        # Counterexample 1: forged commit hash on non-shallow repo must fail, never silently pass.
        if (ROOT / ".git").exists() and _git_output(ROOT, "rev-parse", "--is-shallow-repository").stdout.strip() == "false":
            with self.assertRaisesRegex(AssertionError, "non-shallow checkout"):
                _frozen_source_present_or_shallow(ROOT, "0" * 40)
            # Counterexample 2: external GIT_DIR pollution is stripped and cannot bypass verification.
            with patch.dict(os.environ, {"GIT_DIR": "/nonexistent-git-dir"}):
                self.assertTrue(_frozen_source_present_or_shallow(ROOT, BASELINE["source"]))
        # Counterexample 3: simulated genuine shallow clone returns False (explicit skip path).
        with patch.object(
            subprocess,
            "run",
            side_effect=[
                subprocess.CompletedProcess([], 128, "", "not found"),
                subprocess.CompletedProcess([], 0, "true\n", ""),
            ],
        ):
            self.assertFalse(_frozen_source_present_or_shallow(ROOT, "0" * 40))
        # Simulated non-shallow missing object raises AssertionError regardless of local checkout type.
        with patch.object(
            subprocess,
            "run",
            side_effect=[
                subprocess.CompletedProcess([], 128, "", "not found"),
                subprocess.CompletedProcess([], 0, "false\n", ""),
            ],
        ):
            with self.assertRaisesRegex(AssertionError, "non-shallow checkout"):
                _frozen_source_present_or_shallow(ROOT, "0" * 40)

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
        if not _frozen_source_present_or_shallow(ROOT, sha):
            self.skipTest(f"shallow checkout omits frozen commit {sha}")
        for name, expected_version in GUIDE["crates"].items():
            frozen_readme = subprocess.check_output(
                ["git", "--no-replace-objects", "show", f"{sha}:crates/{name}/README.md"],
                cwd=ROOT,
                env=_clean_git_env(),
            ).decode()
            frozen_cargo = subprocess.check_output(
                ["git", "--no-replace-objects", "show", f"{sha}:crates/{name}/Cargo.toml"],
                cwd=ROOT,
                env=_clean_git_env(),
            ).decode()
            check_author_reference(name, expected_version, frozen_readme, frozen_cargo)
            export = pin_author_links(frozen_readme, sha)
            self.assertNotRegex(export, r"github\.com/Alpenl/iris/(blob|tree)/main/")
            self.assertIn(f"/blob/{sha}/", export)
            self.assertEqual(export, pin_author_links(export, sha))
            with self.assertRaisesRegex(ValueError, "revision"):
                pin_author_links(export.replace(sha, "other-branch", 1), sha)
            worktree_cargo = read(f"crates/{name}/Cargo.toml")
            worktree_readme = read(f"crates/{name}/README.md")
            worktree_version = tomllib.loads(worktree_cargo)["package"]["version"]
            if worktree_version != expected_version:
                with self.assertRaisesRegex(ValueError, "version drift"):
                    check_author_reference(name, expected_version, worktree_readme, worktree_cargo)
            drifted_cargo = frozen_cargo.replace(f'version = "{expected_version}"', 'version = "0.0.10"', 1)
            with self.assertRaisesRegex(ValueError, "version drift"):
                check_author_reference(name, expected_version, frozen_readme, drifted_cargo)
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

    def test_privacy_drift_in_either_release_guide(self):
        # Each edit is made against one real guide. The untouched translation
        # cannot supply a missing claim or decide the expected default.
        for label, en, zh in (
            ("guest access", ("without signing in", "only after signing in"), ("无需登录", "必须登录")),
            ("account linking", ("can link", "automatically link"), ("主动绑定", "自动绑定")),
            ("private repositories", ("Only repositories authorized", "Even repositories not authorized"),
             ("选择允许 Iris 读取", "自动授予 Iris 读取")),
            ("telemetry default", ("enable telemetry by default", "disable telemetry by default"),
             ("默认开启遥测", "默认关闭遥测")),
            ("telemetry default", ("Builds configured with", "Builds without"),
             ("配置了在线服务", "未配置在线服务")),
            ("error control", ("disable error reporting separately", "keep error reporting on"),
             ("只关闭错误上报", "无法关闭错误上报")),
            ("restricted reporting", ("Safe Mode pause reporting", "Safe Mode continue reporting"),
             ("会暂停上报", "会继续上报")),
            ("active installations", ("separately from accounts", "by signed-in account"),
             ("不关联登录账号", "关联登录账号")),
            ("usage fields", ("OS and CPU architecture", "OS and account ID"),
             ("系统和处理器架构", "系统和账号标识")),
            ("first report", ("at least 60 seconds", "at most 60 seconds"), ("至少等 60 秒", "至少等 6 秒")),
            ("statistics retention", ("30 days", "7 days"), ("统计保留 30 天", "统计保留 7 天")),
            ("error fields", ("codes and counts", "codes, paths and counts"), ("代码和次数", "代码、路径和次数")),
            ("manual diagnostics", ("you can send", "Iris automatically sends"), ("可手动发送", "将自动发送")),
            ("manual diagnostics", ("last 32 sanitized errors", "last 320 raw errors"),
             ("最近 32 条脱敏错误记录", "最近 320 条原始错误记录")),
            ("manual diagnostics", ("from this session", "from every session"), ("本次运行", "历次运行")),
            ("report retention", ("after seven days", "after 30 days"), ("报告保留 7 天", "报告保留 30 天")),
            ("excluded data", ("Neither option uploads", "Either option uploads"),
             ("两种方式均不上传", "两种方式均上传")),
            ("offline access", ("sends no sign-in", "sends sign-in"), ("不会发起登录", "会发起登录")),
            ("offline access", ("keeps local features available", "disables local features"),
             ("保留本地功能", "禁用本地功能")),
            ("original media", ("never modifies your media", "modifies your media"), ("不改动你的媒体", "改动你的媒体")),
            ("private history", ("stops recording history", "records history"), ("不记录历史", "记录历史")),
            ("private details", ("Private mode hides", "Private mode keeps"), ("隐私模式下隐藏", "隐私模式下显示")),
            ("private activity", ("hides marks and disables", "shows marks and permits"),
             ("隐藏标记，停用", "显示标记，允许")),
            ("private comparison", ("with privacy mode off", "with privacy mode on"), ("非隐私模式下", "隐私模式下")),
            ("security reports", ("report them privately", "report them publicly"),
             ("请私下报告", "请公开报告")),
            ("security reports", ("[SECURITY.md](SECURITY.md)", "[SECURITY.md](CONTRIBUTING.md)"),
             ("[SECURITY.md](SECURITY.md)", "[SECURITY.md](CONTRIBUTING.md)")),
        ):
            for name, (before, after) in zip(GUIDES, (en, zh), strict=True):
                with self.subTest(name=name, label=label, before=before):
                    original = read(name)
                    self.assertEqual(original.count(before), 1)
                    self.assertEqual(problems(name, original.replace(before, after)), [label])

    def test_new_online_promises_cannot_be_added_to_the_frozen_release(self):
        for name, additions in (
            ("README.md", ("Cloud sync is on by default.", "Feedback is sent automatically.",
                           "Telemetry is disabled by default.", "Signing in automatically syncs history.",
                           "Error reporting is always on.", "Feedback requires an account.",
                           "Sync is enabled by default.")),
            ("README.zh-CN.md", ("登录后默认同步全部历史。", "反馈会自动上传。", "遥测默认关闭。",
                                 "默认公开反馈。", "错误上报默认关闭。", "反馈必须登录。", "默认同步。")),
        ):
            original = read(name)
            for claim in additions:
                with self.subTest(name=name, claim=claim):
                    self.assertEqual(problems(name, original + "\n" + claim + "\n"),
                                     ["unreviewed privacy claim"])

    def test_privacy_claims_must_be_visible_in_the_right_section(self):
        for name, claim, unrelated in (
            ("README.md", "Builds configured with the online service enable telemetry by default.",
             "Audio sync is enabled by default."),
            ("README.zh-CN.md", "配置了在线服务的构建默认开启遥测。", "音画同步默认开启。"),
        ):
            page = read(name)
            self.assertEqual(page.count(claim), 1)
            for hidden in (f"<!-- {claim} -->", f"```text\n{claim}\n```", f"~~{claim}~~", ""):
                with self.subTest(name=name, hidden=hidden):
                    changed = page.replace(claim, hidden) + "\n" + claim
                    self.assertIn("telemetry default", problems(name, changed))
            with self.subTest(name=name, edit="reflow"):
                wrapped = claim.replace("telemetry", "\n**telemetry**").replace("遥测", "\n**遥测**")
                self.assertEqual(problems(name, page.replace(claim, wrapped)), [])
            with self.subTest(name=name, edit="unrelated"):
                self.assertEqual(problems(name, page + "\n" + unrelated), [])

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


if __name__ == "__main__":
    unittest.main()
