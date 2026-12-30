"""Profile UIA counterexamples run without a Windows desktop or real profiles."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch

if __package__:
    from . import probe_profile_uia as probe
else:
    import probe_profile_uia as probe


PAUSE = """\
transport ControlType.Button 暂停 focus=True
transport ControlType.Button 播放 focus=True
"""
NAV = """\
open-palette ControlType.Button 命令面板 focus=True
gallery ControlType.Button 图库侧栏 focus=True
settings ControlType.Button 设置 focus=True
open-palette ControlType.Button 命令面板 focus=True
"""
SETTINGS = """\
dialog ControlType.Window 命令面板 background=hidden
palette-search ControlType.Edit 搜索命令和设置 focus=True
text open_settings
palette-open_settings ControlType.Button 打开设置… focus=True
dialog ControlType.Window 设置 background=hidden
palette-search ControlType.Edit 搜索命令和设置 focus=True
text appearance
palette-appearance ControlType.Button 外观 focus=True
dialog ControlType.Window 外观 background=hidden
palette-search ControlType.Edit 搜索命令和设置 focus=True
appearance-theme ControlType.Button 主题 focus=True
appearance-size ControlType.Button 界面大小 focus=True
appearance-language ControlType.Button 语言 focus=True
dialog ControlType.Window 设置 background=hidden
palette-appearance ControlType.Button 外观 focus=True
retired appearance rejected
palette-back ControlType.Button 返回 focus=True
dialog ControlType.Window 命令面板 background=hidden
palette-open_settings ControlType.Button 打开设置… focus=True
retired settings rejected
retired query rejected
query restored
open-palette ControlType.Button 命令面板 focus=True
"""
PLUGINS = """\
dialog ControlType.Window 命令面板 background=hidden
palette-search ControlType.Edit 搜索命令和设置 focus=True
text 插件中心
palette-plugins ControlType.Button 插件中心 focus=True
"""
NORMAL = """\
dialog ControlType.Window 插件中心 background=hidden
plugin-scope ControlType.StatusBar 还没有插件。无需安装插件也能打开本地视频、音频和图片。
plugins-browse ControlType.Button 选择本地插件目录 JSON 文件 focus=True
plugins-examples ControlType.Button 隔离示例 focus=True
plugins-refresh ControlType.Button 刷新插件状态 focus=True
"""
PRIVATE = """\
dialog ControlType.Window 插件中心 background=hidden
plugin-scope ControlType.StatusBar 隐私窗口只使用内置功能，不显示普通资料的插件和授权。
"""
CLOSE = """\
retired plugin-close rejected
plugins-close ControlType.Button 关闭插件中心 focus=True
open-palette ControlType.Button 命令面板 focus=True
"""
ROWS = {
    "save": PAUSE + "clock 1.1 40 2.5\nposition ControlType.Slider 播放进度 0/15/40\n"
            + NAV + SETTINGS + PLUGINS + NORMAL + NORMAL + CLOSE
            + "position ControlType.Slider 播放进度 0/15/40\nnodes removed\n",
    "private": PAUSE + "clock 0.5 40 1.1\nlaunch-mode ControlType.StatusBar 隐私窗口（实验） observed\n"
               + "position ControlType.Slider 播放进度 0/25/40\n" + NAV + PLUGINS + PRIVATE
               + "plugins-close ControlType.Button 关闭插件中心 focus=True\n"
               + "plugins-refresh ControlType.Button 刷新插件状态 focus=True\n" + PRIVATE
               + "plugins-refresh ControlType.Button 刷新插件状态 focus=True\n" + CLOSE
               + "position ControlType.Slider 播放进度 0/25/40\nnodes removed\n",
    "resume": PAUSE + "clock 15.8 40 1.3\nnodes removed\n",
}


def transcript(stage, pid=42):
    return "".join(f"{pid} {row}\n" for row in ROWS[stage].splitlines())


class ProfileUIATests(unittest.TestCase):
    def test_own_ordered_tree_and_observed_clock_are_required(self):
        for stage in ROWS:
            output = transcript(stage)
            probe.validate(42, stage, output)
            rows = output.splitlines()
            for i, row in enumerate(rows):
                for replacement in ([], [row, row], [row.replace("42 ", "7 ", 1)]):
                    with self.subTest(stage=stage, i=i), self.assertRaises(RuntimeError):
                        probe.validate(42, stage, "\n".join(rows[:i] + replacement + rows[i + 1:]))
        for stage, before, after in (
            ("resume", "15.8", "1.5"), ("resume", "15.8", "25"),
            ("resume", "15.8", "NaN"), ("resume", "1.3", "16"),
            ("resume", "40", "41"), ("private", "0.5", "15"),
            ("private", "隐私窗口（实验）", "普通"), ("private", "隐私窗口只使用", "其他"),
            ("private", "0/25/40", "0/15/40"), ("save", "focus=True", "focus=False"),
            ("save", "background=hidden", "background=visible"),
            ("save", "appearance-theme", "appearance-reset"),
            ("save", "retired settings rejected", "retired settings accepted"),
            ("save", "ControlType.Edit", "ControlType.Text"),
            ("save", "palette-open_settings", "palette-open_file"),
            ("save", "plugins-refresh", "plugins-browse"),
        ):
            with self.subTest(stage=stage, before=before), self.assertRaises(RuntimeError):
                probe.validate(42, stage, transcript(stage).replace(before, after, 1))
        with self.assertRaises(RuntimeError):
            probe.validate(42, "private", transcript("save"))
        with self.assertRaises(RuntimeError):
            probe.validate(42, "save", transcript("private"))

    def test_only_owned_tree_and_safe_controls(self):
        script = probe.helper()
        self.assertIn("Assert-IrisOwner $node", script)
        self.assertIn("::PostKey($handle, $player.Id, $key)", script)
        self.assertIn("Test-IrisRetired 'plugin-close'", script)
        self.assertNotIn("Test-IrisRange 'volume' 37", script)
        self.assertNotIn("Test-IrisRange 'position' 8", script)
        self.assertNotRegex(script, r"(?i)SendKeys|SendInput|keybd_event|RootElement|FocusedElement|"
                                    r"SetForegroundWindow|AttachThreadInput|GetDesktopWindow|CopyFromScreen")
        self.assertIn("Get-IrisFocus 'plugins-browse'", script)
        self.assertIn("Get-IrisTab 'plugins-examples'", script)
        self.assertIn("Find-IrisNode 'plugins-examples'", script)
        self.assertNotIn("Invoke-IrisButton 'plugins-examples'", script)
        allowed = script.partition("function Invoke-ProfileButton")[2].partition("function Get-ProfileDialog")[0]
        self.assertIn("'palette-appearance'", allowed)
        self.assertNotRegex(allowed, r"'(plugins-browse|appearance-[^']+)'")
        self.assertNotRegex(script, r"(?i)Invoke-IrisButton .*browse|Send-IrisKey 13\b")
        with patch.object(probe.base, "UIA", "$window.CloseMainWindow()"):
            with self.assertRaises(RuntimeError):
                probe.helper()

    def test_dialog_transition_never_uses_a_retired_or_foreign_peer(self):
        dialog = probe.helper().split("function Get-ProfileDialog", 1)[1].split("function Get-ProfileSearch", 1)[0]
        checks = ["Assert-IrisOwner $window", "$window.FindAll", "$owner = $page.Current.ProcessId",
                  "if ($null -eq $owner) { return }", "if ($owner -ne $player.Id) { throw 'wrong owner' }",
                  "$page.Current.Name -ceq $title", "$page = Get-IrisDialog", "Assert-IrisOwner $page",
                  "if ($page.Current.Name -cne $title)"]
        offsets = [dialog.index(line) for line in checks]
        self.assertEqual(offsets, sorted(offsets))

    def test_private_window_and_closed_dialog_hide_bundled_packages(self):
        script = probe.helper()
        check = script.split("function Test-ProfilePluginPage", 1)[1].split("function Test-ProfilePlugins", 1)[0]
        private = check.split("if ($privateMode)", 1)[1].split("throw 'private directory access'", 1)[0]
        closed = script.split("function Get-ProfileReturn", 1)[1].split("function Test-ProfileSettings", 1)[0]
        self.assertIn("Find-IrisNode 'plugins-offline-open'", private)
        for node in ("plugins-bundle-inspect", "plugins-bundle-list"):
            self.assertIn(f"Find-IrisNode '{node}'", private)
            self.assertIn(node, closed)
        self.assertNotIn("Invoke-BundleButton", script)
        self.assertNotIn("Get-IrisTab 'plugins-bundle-inspect'", script)

    def test_refresh_rechecks_identity_after_a_retired_inventory_button(self):
        body = probe.helper().split("function Test-ProfilePluginPage", 1)[1]
        query = body.split("Wait-Iris 'plugin-inventory'", 1)[1].split("$null = Get-ProfileDialog", 1)[0]
        checks = ["Assert-IrisOwner $window", "$window.FindAll", "if ($items.Count -gt 1)",
                  "$owner = $item.Current.ProcessId", "if ($null -eq $owner) { return }",
                  "if ($owner -ne $player.Id) { throw 'wrong owner' }", "$item.GetRuntimeId()",
                  "if ($identity -and $identity -cne $old)", "ElementNotAvailableException"]
        offsets = [query.index(line) for line in checks]
        self.assertEqual(offsets, sorted(offsets))
        self.assertNotIn("Invoke-", query)
        self.assertNotIn("Send-", query)
        self.assertNotIn("Find-IrisNode 'plugins-refresh'", query)
        self.assertLess(body.index("Assert-IrisOwner $ready"), body.index("$messages ="))

    def test_non_windows_fails_before_creating_a_player(self):
        with patch.object(probe.sys, "platform", "darwin"), patch.object(subprocess, "Popen") as launch:
            with self.assertRaisesRegex(RuntimeError, "Windows"):
                probe.run(Path("does-not-exist"))
            launch.assert_not_called()

    def setUp(self):
        self.binary = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve() / "iris.exe"
        self.binary.touch()

    def launch(self, fault=None):
        self.actions = []
        self.children = []
        profile = None
        count = 0

        def check_env(kwargs):
            env = kwargs["env"]
            root = kwargs["cwd"]
            for name in ("TEMP", "TMP", "TMPDIR", "USERPROFILE", "HOME", "LOCALAPPDATA", "APPDATA"):
                self.assertEqual(Path(env[name]), root)
            self.assertNotIn("IRIS_SETTINGS", env)
            self.assertEqual(kwargs["stdin"], subprocess.DEVNULL)
            return root

        def spawn(command, **kwargs):
            root = check_env(kwargs)
            phase = ("save", "private", "resume")[len(self.children)]
            clip = root / "media" / "clip.y4m"
            args = ["--private-window"] if phase == "private" else ["--dev-profile", profile]
            self.assertEqual(command, [self.binary, *args, clip])
            self.assertFalse(any(k.startswith("IRIS_") for k in kwargs["env"]))
            self.actions.append(phase)
            player = MagicMock(pid=401 + len(self.children))
            self.children.append(player)
            player.wait.return_value = 0
            if fault == "stalled-exit":
                player.wait.side_effect = [subprocess.TimeoutExpired(command, 3), 0]
            player.poll.return_value = None if fault in ("hung", "foreground", "stalled-exit") else 0
            return player

        def execute(command, **kwargs):
            nonlocal profile, count
            self.root = root = check_env(kwargs)
            self.assertIn(kwargs["timeout"], range(1, 100))
            if command[0] == self.binary:
                self.assertFalse(any(k.startswith("IRIS_") for k in kwargs["env"]))
                _, mode, path, action, *extra = command
                self.assertEqual(mode, "--probe-profile")
                self.actions.append(action)
                if action == "init":
                    self.assertIsNone(profile)
                    profile = path
                    self.assertEqual(profile.parent, root)
                    self.assertRegex(profile.name, r"^iris-next-restart-[a-f0-9]{32}$")
                    self.assertFalse(profile.exists())
                    profile.mkdir()
                    (profile / "state").write_bytes(b"normal")
                self.assertEqual(path, profile)
                self.assertEqual(extra, [root / "media"] if action == "import" else [])
                if action == "import":
                    clip = extra[0] / "clip.y4m"
                    self.assertEqual(list(extra[0].iterdir()), [clip])
                    data = clip.read_bytes()
                    self.assertTrue(data.startswith(b"YUV4MPEG2 W96 H64 F10:1 Ip A1:1 C420jpeg\n"))
                    self.assertLess(len(data), 16 * 1024 * 1024)
                    self.assertEqual(data.count(b"FRAME\n"), 400)
                if action == "inspect":
                    count += 1
                record = dict(revision=0 if action == "init" else 1 + min(count, 1),
                              library=0 if action == "init" else 2, progress=int(count > 0),
                              layout=count > 0, resume=True, seek_step=5.0, simultaneous=True)
                if fault == "disabled":
                    record["resume"] = False
                if fault == "lost-library" and count == 3:
                    record["library"] -= 1
                if fault == "invalid":
                    record["progress"] = False
                if fault == "not-imported":
                    record["library"] = 0
                if fault == "not-saved":
                    record["progress"] = 0
                if fault == "private-revision" and count == 2:
                    record["revision"] += 1
                if fault == "bad-json":
                    return subprocess.CompletedProcess(command, 0, stdout="not-json private-data", stderr="")
                return subprocess.CompletedProcess(command, 0, stdout=json.dumps(record) + "\n", stderr="")

            self.assertEqual(command[0], self.binary.parent / "System32/WindowsPowerShell/v1.0/powershell.exe")
            self.assertEqual(kwargs["creationflags"], subprocess.CREATE_NO_WINDOW)
            self.assertIn("-NoProfile", command)
            self.assertIn("-NonInteractive", command)
            self.assertLess(len(subprocess.list2cmdline(command).encode("utf-16-le")) // 2, 32767)
            player = self.children[-1]
            self.assertEqual(kwargs["env"]["IRIS_UIA_PID"], str(player.pid))
            phase = self.actions[-1]
            self.assertEqual(kwargs["env"]["IRIS_UIA_STAGE"], phase)
            self.assertEqual(kwargs["env"]["IRIS_UIA_M2"], "1")
            if fault == "hung":
                raise subprocess.TimeoutExpired(command, kwargs["timeout"])
            if fault == "foreground":
                return subprocess.CompletedProcess(command, 1, stdout="private-data", stderr="private-data")
            if fault == "private-write" and phase == "private":
                (profile / "state").write_bytes(b"changed")
            if fault == "leak":
                (root / "iris-next-dev-leaked").mkdir()
            if fault == "wrong-pid":
                return subprocess.CompletedProcess(command, 0, stdout=transcript(phase, 99), stderr="")
            return subprocess.CompletedProcess(command, 0, stdout=transcript(phase, player.pid), stderr="")

        ambient = {"SYSTEMROOT": str(self.binary.parent), "IRIS_SETTINGS": "private-data",
                   "IRIS_UIA_PID": "99", "IRIS_UIA_STAGE": "fake"}
        with patch.dict(probe.os.environ, ambient), patch.object(probe.sys, "platform", "win32"), \
             patch.object(subprocess, "CREATE_NO_WINDOW", 0x08000000, create=True), \
             patch.object(subprocess, "Popen", side_effect=spawn), \
             patch.object(subprocess, "run", side_effect=execute), patch("builtins.print"):
            probe.run(self.binary)

    def test_profile_snapshot_checks_bytes_even_when_timestamps_match(self):
        root = self.binary.parent
        before = probe._snapshot(root)
        stamp = self.binary.stat().st_mtime_ns
        self.binary.write_bytes(b"altered")
        os.utime(self.binary, ns=(stamp, stamp))
        self.assertNotEqual(before, probe._snapshot(root))
        with patch.object(Path, "open") as read, patch.object(Path, "lstat") as meta:
            meta.return_value.st_file_attributes = 0x400  # Windows reparse point
            with self.assertRaisesRegex(RuntimeError, "link"):
                probe._snapshot(root)
            read.assert_not_called()

    def test_owned_restart_private_isolation_and_teardown(self):
        self.launch()
        self.assertEqual(self.actions, ["init", "import", "save", "inspect", "private", "inspect",
                                        "resume", "inspect"])
        self.assertFalse(self.root.exists())
        for child in self.children:
            child.wait.assert_called()
            child.kill.assert_not_called()

    def test_fails_closed_without_exposing_reports_or_leaving_children(self):
        for reason in ("invalid", "not-imported", "not-saved", "bad-json", "wrong-pid", "private-revision",
                       "private-write", "leak", "hung", "foreground", "stalled-exit", "disabled", "lost-library"):
            with self.subTest(reason=reason), self.assertRaises(RuntimeError) as failure:
                self.launch(reason)
            self.assertNotIn("private-data", str(failure.exception))
            self.assertFalse(self.root.exists())
            if reason in ("hung", "foreground", "stalled-exit"):
                self.assertEqual(len(self.children), 1)
                self.children[0].kill.assert_called_once_with()
                self.children[0].wait.assert_called()
            if reason in ("invalid", "not-imported", "bad-json", "disabled"):
                self.assertFalse(self.children)


if __name__ == "__main__":
    unittest.main()
