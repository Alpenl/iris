"""Offline counterexamples for the ordinary Windows workspace flow."""
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch

if __package__:
    from . import probe_workspace_uia as probe
else:
    import probe_workspace_uia as probe


# Independent UIA observations. The same named controls reappear with new
# identities, and the second preset must preserve an intentionally paused clock.
CONFIGURE = """live 101
transport ControlType.Button 暂停 focus=True
clock original playing 0.900/2.700/90.000 1600
open-palette ControlType.Button 命令面板 focus=True
dialog ControlType.Window 命令面板 background=hidden
palette-search ControlType.Edit 搜索命令和设置 focus=True
text cycle_preset
palette-cycle_preset ControlType.Button 循环切换工作区预设 focus=True
workspace-bar ControlType.Group 当前窗口工作区 · 浏览 right
workspace-restore ControlType.Button 恢复此窗口原有设置 focus=True
retired palette rejected
clock activated playing 2.700/3.600/90.000 1600
workspace-open_prev ControlType.Button 上一个媒体 focus=True
workspace-toggle_pause ControlType.Button 播放 / 暂停 focus=True
clock browse paused 3.600/3.600/90.000 1600
workspace-open_next ControlType.Button 下一个媒体 focus=True
workspace-toggle_mute ControlType.Button 静音 / 取消静音 focus=True
workspace-source ControlType.Button 选择本地文件夹… focus=True
workspace-reference ControlType.Button 新建参考窗… focus=True
workspace-edit ControlType.Button 调整预设… focus=True
workspace-next ControlType.Button 切换预设 focus=True
workspace-bar ControlType.Group 当前窗口工作区 · 逐帧对照 left
workspace-restore ControlType.Button 恢复此窗口原有设置 focus=True
retired browse rejected
retired switch rejected
clock compare paused 3.600/3.600/90.000 1600
workspace-frame_back ControlType.Button 上一帧 focus=True
workspace-toggle_pause ControlType.Button 播放 / 暂停 focus=True
clock resumed playing 3.600/5.400/90.000 1600
workspace-frame_forward ControlType.Button 下一帧 focus=True
workspace-toggle_fullscreen ControlType.Button 切换全屏 focus=True
workspace-source ControlType.Button 浏览 WebDAV 来源… focus=True
workspace-reference ControlType.Button 新建静音预览窗… focus=True
workspace-edit ControlType.Button 调整预设… focus=True
workspace-bar ControlType.Group 当前窗口工作区 · 调整预设 left
workspace-side ControlType.Button 控件位置 · 左侧 focus=True
workspace-side ControlType.Button 控件位置 · 右侧 focus=True
retired side rejected
workspace-clock ControlType.Button 时间 · 显示 focus=True
workspace-buttons ControlType.Button 切换按钮组 · 上一帧 · 播放 / 暂停 · 下一帧 · 切换全屏 focus=True
workspace-buttons ControlType.Button 切换按钮组 · 快退 · 播放 / 暂停 · 快进 · 切换播放循环模式 focus=True
retired buttons rejected
workspace-source-choice ControlType.Button 来源 · 浏览 WebDAV 来源… focus=True
workspace-source-choice ControlType.Button 来源 · 隐藏 focus=True
retired source-choice rejected
workspace-reference-choice ControlType.Button 双窗 · 新建静音预览窗… focus=True
workspace-reference-choice ControlType.Button 双窗 · 隐藏 focus=True
retired reference-choice rejected
workspace-theme ControlType.Button 主题 · 跟随本窗 focus=True
workspace-theme ControlType.Button 主题 · 石墨模块 focus=True
retired theme rejected
workspace-theme ControlType.Button 主题 · OLED 纯黑暗房 focus=True
retired theme rejected
workspace-apply ControlType.Button 保存并应用到本窗 focus=True
workspace-bar ControlType.Group 当前窗口工作区 · 我的预设 right
workspace-restore ControlType.Button 恢复此窗口原有设置 focus=True
retired apply rejected
workspace-seek_back ControlType.Button 快退 focus=True
workspace-toggle_pause ControlType.Button 播放 / 暂停 focus=True
workspace-seek_forward ControlType.Button 快进 focus=True
workspace-cycle_playback_mode ControlType.Button 切换播放循环模式 focus=True
workspace-edit ControlType.Button 调整预设… focus=True
clock personal playing 9.000/10.800/90.000 1600
"""

RESTORE = """live 101
transport ControlType.Button 暂停 focus=True
workspace-bar ControlType.Group 当前窗口工作区 · 我的预设 right
workspace-restore ControlType.Button 恢复此窗口原有设置 focus=True
retired restore rejected
retired personal rejected
open ControlType.Button 打开文件 focus=True
transport ControlType.Button 暂停 focus=True
clock restored playing 21.600/23.400/90.000 1600
"""


def observed(body):
    return "".join(f"77 {line}\n" for line in body.splitlines())


class WorkspaceUIA(unittest.TestCase):
    def test_exact_rows_order_owner_and_handle_are_required(self):
        for stage, body, position in (("configure", CONFIGURE, 10.8), ("restore", RESTORE, 23.4)):
            report = observed(body)
            self.assertEqual(probe.validate(77, 101, stage, report), position)
            for row in report.splitlines(True):
                for change in ("", row * 2, row.replace("77 ", "78 ", 1)):
                    with self.subTest(stage=stage, row=row), self.assertRaises(RuntimeError):
                        probe.validate(77, 101, stage, report.replace(row, change, 1))
            with self.assertRaises(RuntimeError):
                probe.validate(77, 102, stage, report)

    def test_reused_actions_wrong_side_stopped_or_unpaused_clocks_are_failures(self):
        for before, after in (
            ("ControlType.Group", "ControlType.Text"), ("focus=True", "focus=False"),
            ("浏览 right", "浏览 left"), ("我的预设 right", "我的预设 left"),
            ("cycle_preset", "open_file"), ("retired browse rejected", "retired browse accepted"),
            ("retired buttons rejected", "retired buttons accepted"),
            ("retired source-choice rejected", "retired source-choice accepted"),
            ("retired reference-choice rejected", "retired reference-choice accepted"),
            ("retired theme rejected", "retired theme accepted"),
            ("主题 · OLED 纯黑暗房", "主题 · 跟随本窗"),
            ("来源 · 隐藏", "来源 · 浏览 WebDAV 来源…"), ("双窗 · 隐藏", "双窗 · 新建静音预览窗…"),
            ("2.700", "0.900"), ("2.700/3.600", "2.700/2.700"), ("3.600/3.600", "3.600/5.400"),
            ("compare paused 3.600/3.600", "compare paused 4.500/4.500"),
            ("resumed playing", "resumed paused"), ("10.800", "9.000"),
            ("90.000", "50.000"), ("1600", "1"), ("0.900", "NaN"),
            ("9.000/10.800", "0.000/1.800"), ("workspace-apply", "workspace-import"),
        ):
            with self.subTest(value=before), self.assertRaises(RuntimeError):
                probe.validate(77, 101, "configure", observed(CONFIGURE.replace(before, after, 1)))

    def test_two_windows_require_distinct_live_handles_and_a_native_default_peer(self):
        report = "77 101 personal\n77 202 default\n"
        probe.validate_pair(77, 101, 202, report)
        for bad in (report.replace("202", "101"), report[::-1], report + report,
                    report.replace("default", "personal"), report.replace("77", "13")):
            with self.assertRaises(RuntimeError):
                probe.validate_pair(77, 101, 202, bad)
        with self.assertRaises(RuntimeError):
            probe.validate_pair(77, 101, 101, report.replace("202", "101"))

    def test_never_search_the_desktop_or_activate_a_picker(self):
        for stage in ("configure", "restore", "pair"):
            script = probe.helper(stage)
            argv = ["powershell.exe", "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", script]
            self.assertLess(len(subprocess.list2cmdline(argv).encode("utf-16-le")), 60000)
            self.assertEqual(script.count("GetProcessById([int]$env:IRIS_UIA_PID)"), 1)
            self.assertNotRegex(script, r"RootElement|SendInput|SendKeys|SetForegroundWindow|AttachThreadInput|"
                                        r"Get-Process|Start-Process|Stop-Process|Invoke-Expression|CloseMainWindow|"
                                        r"CopyFromScreen|\.Close\(|GetOpenFileName|ShowDialog")
            if stage == "pair":
                self.assertNotRegex(script, r"SetFocus|\.Invoke\(|PostMessage|PostKey")
                self.assertIn("$live -notin $frames -or $peer -notin $frames", script)
            else:
                self.assertIn("$handle.ToInt64() -ne [long]$env:IRIS_UIA_LIVE", script)
                self.assertIn("!$item.Current.HasKeyboardFocus", script)
                self.assertIn("GetForegroundWindow() == hwnd", script)
                self.assertIn("owner == pid", script)
                self.assertNotIn("Invoke-IrisButton $button", script)
        self.assertNotRegex(probe.WORKSPACE, r"'workspace-(source|reference|import|export)'|'open'")
        self.assertNotRegex(probe.CONFIGURE + probe.RESTORE, r"Invoke-Workspace '(workspace-(source|reference|"
                            r"import|export)|open)'|Send-IrisKey|Invoke-IrisButton")
        with patch.object(probe.profile.base, "UIA", probe.profile.base.UIA + "\n    function Test-IrisVideo()"):
            with self.assertRaisesRegex(RuntimeError, "unrecognized"):
                probe.helper("configure")
        with self.assertRaisesRegex(RuntimeError, "unknown"):
            probe.helper("bogus")

    def test_exit_wrong_window_and_clock_regression_fail_closed(self):
        with patch.object(probe.sys, "platform", "linux"), patch.object(subprocess, "Popen") as spawn:
            with self.assertRaisesRegex(RuntimeError, "Windows"):
                probe.run(Path("missing.exe"))
            spawn.assert_not_called()
        with self.assertRaises(RuntimeError):
            probe.validate(77, 101, "restore", observed(RESTORE), previous=22.5)
        with self.assertRaises(RuntimeError):
            probe.validate(77, 0, "restore", observed(RESTORE.replace("live 101", "live 0")))
        trial = probe.Trial(Path("ordinary.exe"), Path("fixture"), {"SYSTEMROOT": "system"})
        player = MagicMock(pid=77)
        player.poll.return_value = 0
        with patch.object(probe.profile, "_command") as run:
            with self.assertRaisesRegex(RuntimeError, "exited"):
                trial.workspace(player, "restore", {90: (101, 1.0)})
            run.assert_not_called()

    def _exercise(self, fault=None):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            binary = root / "ordinary.exe"
            env = probe.forward.restart.environment("windows", root, {"SYSTEMROOT": "system", "IRIS_DATA_DIR": "other"})
            selector = ["--profile-dir", root / "普通资料"]
            primary = root / "media" / "原窗 A.y4m"
            forwarded = root / "media" / "转发 媒体 #2.y4m"
            self.owner = MagicMock(pid=77)
            self.owner.returncode = None
            self.owner.poll.side_effect = lambda: self.owner.returncode
            self.closed = []
            self.opened = []
            self.stages = []
            actions = [
                (["--probe-video"], False, b"usage: iris [--check-startup]"),
                ([*selector, "--init-profile"], True, b"iris-next: profile initialized\n"),
                ([*selector, "--", forwarded], True, b""),
                ([*selector, "--verify-profile"], True, b"iris-next: profile verified\n"),
            ]
            samples = [
                ("observe", "77 101 normal 0 5 0.000/90.000\n77 101 normal 1 1605 0.900/90.000\n"),
                ("configure", observed(CONFIGURE)),
                ("observe", "77 101 normal 0 5 11.700/90.000\n77 202 normal 0 10 0.500/50.000\n"
                            "77 101 normal 1 1605 13.500/90.000\n77 202 normal 1 1610 2.000/50.000\n"),
                ("pair", "77 101 personal\n77 202 default\n"),
                ("close", "77 202 closed\n"),
                ("observe", "77 101 normal 0 5 14.400/90.000\n77 101 normal 1 1605 16.200/90.000\n"),
                ("restore", observed(RESTORE)),
                ("close", "77 101 closed\n"),
            ]

            def wait(timeout):
                self.assertLessEqual(timeout, 8)
                self.owner.returncode = 0
                return 0

            self.owner.wait.side_effect = wait

            def command(argv, **kw):
                expected, success, text = actions.pop(0)
                self.assertEqual(argv, [binary, *expected])
                self.assertEqual((kw["cwd"], kw["env"], kw["timeout"]), (root, env, 15))
                if expected == ["--probe-video"] and fault == "devtools":
                    text = b"probe clip required"
                if "--init-profile" in expected:
                    profile = selector[1] / "iris-next"
                    profile.mkdir()
                    (profile / "profile.id").write_bytes(b"synthetic")
                if forwarded in expected:
                    self.assertIsNone(self.owner.poll())
                    self.opened.append(forwarded)
                    if fault == "identity changed":
                        (selector[1] / "iris-next/profile.id").write_bytes(b"changed")
                return subprocess.CompletedProcess(argv, 0 if success else 1, stdout=text if success else b"",
                                                   stderr=b"" if success else b"iris-next-dev: " + text)

            def ui(argv, cwd, local, timeout):
                stage, report = samples.pop(0)
                self.assertEqual((cwd, local["IRIS_UIA_PID"]), (root, "77"))
                self.assertEqual(local["USERPROFILE"], str(root))
                self.assertNotIn("IRIS_DATA_DIR", local)
                self.assertIn("-NonInteractive", argv)
                self.assertLessEqual(timeout, 40)
                self.stages.append(stage)
                if stage in ("observe", "close"):
                    self.assertEqual(argv[-1], probe.forward.UIA)
                    if stage == "close":
                        self.closed.append(int(local["IRIS_UIA_CLOSE"]))
                    if fault == "rewind" and "11.700" in report:
                        return report.replace("11.700", "5.400").replace("13.500", "7.200")
                    return report
                self.assertEqual(argv[-1], probe.helper(stage))
                self.assertEqual(local["IRIS_UIA_LIVE"], "101")
                self.assertEqual(local["IRIS_UIA_PEER"], "202" if stage == "pair" else "0")
                if fault == "timeout" and stage == "configure":
                    raise RuntimeError("timeout")
                if fault == "owner died" and stage == "pair":
                    self.owner.returncode = 1
                if fault == "inherited" and stage == "pair":
                    return report.replace("default", "personal")
                if fault == "frozen" and stage == "restore":
                    return report.replace("23.400", "21.600")
                return report

            with (
                patch.object(subprocess, "Popen", return_value=self.owner) as spawn,
                patch.object(subprocess, "run", side_effect=command),
                patch.object(probe.forward.restart, "check_initialized"),
                patch.object(probe.profile, "_command", side_effect=ui),
            ):
                probe.Trial(binary, root, env).exercise()
            self.assertEqual(spawn.call_count, 1)
            self.assertEqual(spawn.call_args.args[0], [binary, *selector, "--", primary])
            self.assertEqual(spawn.call_args.kwargs["env"], env)
            self.assertFalse(actions or samples)

    def test_ordinary_flow_touches_only_owned_windows_and_restores_the_original(self):
        self._exercise()
        self.assertEqual(self.closed, [202, 101])
        self.assertEqual(len(self.opened), 1)
        self.owner.kill.assert_not_called()

    def test_failures_do_not_retry_gestures_or_clean_up_unowned_windows(self):
        for fault, closed in (("devtools", []), ("timeout", []), ("owner died", []), ("rewind", []),
                              ("inherited", []), ("frozen", [202]), ("identity changed", [202, 101])):
            with self.subTest(fault=fault):
                with self.assertRaises(RuntimeError):
                    self._exercise(fault)
                self.assertEqual(self.closed, closed)
                self.assertLessEqual(len(self.opened), 1)
                self.assertLessEqual(self.stages.count("configure"), 1)
                if fault in ("devtools", "owner died", "identity changed"):
                    self.owner.kill.assert_not_called()
                else:
                    self.owner.kill.assert_called_once_with()
                    self.assertIsNotNone(self.owner.poll())


if __name__ == "__main__":
    unittest.main()
