"""Offline evidence and ownership checks for the Windows account exercise."""
import contextlib
import io
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import probe_account_uia as probe
else:
    import probe_account_uia as probe


def transcript(stage, pid=42):
    return "".join(f"{pid} {row}\n" for row in probe.expected(stage))


PRIVATE_ORACLE = [
    "transport ControlType.Button 暂停 focus=True",
    "transport ControlType.Button 播放 focus=True",
    "launch-mode ControlType.StatusBar 隐私窗口（实验） observed",
    "open-palette ControlType.Button 命令面板 focus=True",
    "dialog ControlType.Window 命令面板 background=hidden",
    "palette-search ControlType.Edit 搜索命令和设置 focus=True",
    "text guest sync",
    "palette-account ControlType.Button 账号与同步 focus=True",
    "dialog ControlType.Window 账号与同步 background=hidden",
    "local private",
    "trial unavailable",
    "palette-search ControlType.Edit 搜索命令和设置 focus=True",
    "dialog ControlType.Window 命令面板 background=hidden",
    "palette-account ControlType.Button 账号与同步 focus=True",
    "open-palette ControlType.Button 命令面板 focus=True",
    "transport ControlType.Button 播放 focus=True",
    "nodes removed",
]

REOPEN_ORACLE = [
    "transport ControlType.Button 暂停 focus=True",
    "transport ControlType.Button 播放 focus=True",
    "open-palette ControlType.Button 命令面板 focus=True",
    "dialog ControlType.Window 命令面板 background=hidden",
    "palette-search ControlType.Edit 搜索命令和设置 focus=True",
    "text guest sync",
    "palette-account ControlType.Button 账号与同步 focus=True",
    "dialog ControlType.Window 账号与同步 background=hidden",
    "local recording",
    "palette-search ControlType.Edit 搜索命令和设置 focus=True",
    "text 离线账号演练",
    "palette-account-trial ControlType.Button 离线账号演练 focus=True",
    "dialog ControlType.Window 离线账号演练 background=hidden",
    "trial 访客 · 模拟请求 0 私库未授权 · 来源未授权 设备 1",
    "palette-search ControlType.Edit 搜索命令和设置 focus=True",
    "dialog ControlType.Window 账号与同步 background=hidden",
    "palette-account-trial ControlType.Button 离线账号演练 focus=True",
    "dialog ControlType.Window 命令面板 background=hidden",
    "palette-account ControlType.Button 账号与同步 focus=True",
    "open-palette ControlType.Button 命令面板 focus=True",
    "transport ControlType.Button 播放 focus=True",
    "nodes removed",
]


class AccountUIATests(unittest.TestCase):
    def test_the_driver_reads_widgets_with_the_existing_owned_foreground_checks(self):
        for stage in ("exercise", "private", "reopen"):
            script = probe.helper(stage)
            for check in ("$env:IRIS_UIA_PID", "$node.Current.ProcessId -ne $player.Id",
                          "GetForegroundWindow() == hwnd", "Assert-IrisOwner $window",
                          "Test-LocalNotice $page", "Get-ProfileResult $page 'guest sync'",
                          "Get-IrisTab $id $label", "Close-LocalAccount", "nodes removed"):
                self.assertIn(check, script)
            self.assertNotRegex(script, r"(?i)Invoke-WebRequest|Start-Process|ShellExecute|"
                                        r"SendKeys|SetForegroundWindow|OpenClipboard|https?://")
            self.assertNotIn("function Read-LocalRecording", script)
            self.assertLess(len(subprocess.list2cmdline([script]).encode("utf-16-le")) // 2, 31000)
            probe.profile.base._compare(42, transcript(stage), probe.expected(stage))
        with self.assertRaises(RuntimeError):
            probe.helper("production")

    def test_remount_retries_only_stale_reads_under_the_owned_root(self):
        for stage in ("exercise", "reopen"):
            script = probe.helper(stage)
            wait = probe.section(script, "        $null = Wait-Iris $mount {",
                                 "        $script:trial = Get-ProfileDialog")
            checks = [
                "Assert-IrisOwner $window", "$window.FindAll($scope, $selector)",
                "if ($items.Count -gt 1) { throw 'ambiguous node' }", "$owner = $field.Current.ProcessId",
                "if ($null -eq $owner) { $script:stage = $mount + '-stale'; return }",
                "if ($owner -ne $player.Id) { throw 'wrong owner' }",
                "if (!$field.Current.HasKeyboardFocus) { return }",
                "if ($field.GetCurrentPattern($valuePattern).Current.Value -cne '') { return }",
                "catch [System.Windows.Automation.ElementNotAvailableException]",
                "Assert-IrisOwner $field", "$field.Current.Name -ceq '搜索命令和设置' -and $field.Current.HasKeyboardFocus",
            ]
            positions = [wait.index(check) for check in checks]
            self.assertEqual(positions, sorted(positions))
            self.assertEqual(wait.count("catch"), 1)
            self.assertNotRegex(wait, r"Invoke|SetFocus|SetValue|Send-IrisKey")
            self.assertEqual(script.count("Read-Trial 'guest'"), 1)
            self.assertEqual(script.count("Read-Trial 'reentry'"), int(stage == "exercise"))
            self.assertIn("if ($step -cin 'guest', 'reentry')", script)

    def test_guest_and_private_windows_never_auto_login(self):
        private = probe.helper("private")
        self.assertIn("if (Find-IrisNode 'palette-account-trial' $page)", private)
        self.assertNotIn("Invoke-Trial", private)
        self.assertNotIn("Invoke-Trial 'google'", probe.helper("reopen"))
        self.assertEqual(transcript("exercise").count("trial 访客 · 模拟请求 0 私库未授权 · 来源未授权"), 2)
        self.assertIn("trial 访客 · 模拟请求 0 私库未授权 · 来源未授权", transcript("reopen"))
        self.assertNotIn("待确认", transcript("reopen"))
        self.assertNotIn("trial-google", transcript("private"))
        self.assertNotIn("trial-google", transcript("reopen"))

    def test_switched_user_must_reject_both_replies_without_losing_pending_edits(self):
        script = probe.helper("exercise")
        steps = [line.split("'")[1] for line in script.splitlines() if line.startswith("    Invoke-Trial '")]
        self.assertEqual(steps, [
            "google", "create", "samples", "favorites", "preview", "confirm",
            "logout", "cancel", "github", "login-reply", "edit-reply",
            "link", "unlink", "repository", "source", "revoke-repository", "repository",
            "revoke-source", "logout", "google", "recover", "favorites", "preview", "confirm",
            "all", "preview", "confirm", "edit-reply",
        ])
        self.assertIn("$lines[1], $lines[2]", script)
        self.assertIn("Write-IrisNode $note 'observed'", script)
        self.assertNotIn(probe.STALE, script)
        output = transcript("exercise")
        self.assertEqual(output.count("trial B · GitHub · 待确认 0 · 模拟请求 7"), 3)
        self.assertEqual(output.count("已拒收失效的回执或操作。"), 2)
        self.assertIn("trial 访客 · 模拟请求 14 私库已授权 · 来源未授权", output)
        self.assertIn("trial A · Google · 待确认 1 · 模拟请求 15", output)
        self.assertIn("trial A · Google · 待确认 0 · 模拟请求 19", output)

    def test_each_trial_receipt_requires_a_named_nonfocusable_status_on_the_same_page(self):
        script = probe.helper("exercise")
        self.assertIn("Find-IrisNode 'palette-status' $trial", script)
        self.assertIn("if (!$note)", script)
        self.assertIn("if ($note.Current.ControlType -ne $types::StatusBar)", script)
        self.assertIn("if ($note.Current.IsKeyboardFocusable)", script)
        first = "42 palette-status ControlType.StatusBar 模拟授权仅限本次演练。 observed\n"
        output = transcript("exercise")
        self.assertIn(first, output)
        self.assertEqual(output.count("42 palette-status ControlType.StatusBar "), len(probe.STEPS))
        for changed in ("", first * 2, first.replace("palette-status", "palette-tip"),
                        first.replace("StatusBar", "Text"), first.replace("42 ", "43 ")):
            with self.subTest(changed=changed), self.assertRaises(RuntimeError):
                probe.profile.base._compare(42, output.replace(first, changed, 1), probe.expected("exercise"))

    def test_forged_ownership_authority_focus_and_replay_evidence_is_rejected(self):
        for stage, before, after in [
            ("exercise", "42 trial-google", "99 trial-google"),
            ("exercise", "42 trial B · GitHub · 待确认 0", "42 trial A · Google · 待确认 1"),
            ("exercise", "访客 · 模拟请求 5", "访客 · 待确认 1 · 模拟请求 5"),
            ("exercise", "A · Google · 待确认 1 · 模拟请求 15", "A · Google · 待确认 0 · 模拟请求 15"),
            ("exercise", "已拒收失效的回执或操作。", "已核对模拟回执并保存修订。"),
            ("exercise", "设备 1 · 未解锁", "设备 1 · 已解锁"),
            ("exercise", "本机 4 · 远端 0 · 未选 3", "本机 4 · 远端 0 · 未选 0"),
            ("exercise", "本机 4 · 远端 1 · 未选 0", "本机 4 · 远端 0 · 未选 0"),
            ("exercise", "已合并，无需上传。", "已再次上传。"),
            ("exercise", "待确认 3 · 模拟请求 19", "待确认 4 · 模拟请求 19"),
            ("exercise", "登录方式属于另一账号，未合并。", "已合并。"),
            ("exercise", "须保留一种登录方式。", "已移除。"),
            ("exercise", "私库未授权 · 来源已授权", "私库未授权 · 来源未授权"),
            ("exercise", "模拟请求 14 私库已授权 · 来源未授权", "模拟请求 14 私库已授权 · 来源已授权"),
            ("exercise", "送回旧登录回执 focus=True", "送回旧登录回执 focus=False"),
            ("exercise", "42 retired google rejected\n", ""),
            ("private", "trial unavailable", "trial available"),
            ("reopen", "访客 · 模拟请求 0", "访客 · 模拟请求 1"),
            ("reopen", "42 nodes removed\n", "42 nodes removed\n42 nodes removed\n"),
        ]:
            with self.subTest(stage=stage, before=before):
                original = transcript(stage)
                altered = original.replace(before, after, 1)
                self.assertNotEqual(original, altered)
                with self.assertRaises(RuntimeError):
                    probe.profile.base._compare(42, altered, probe.expected(stage))

    def test_only_the_launched_process_receives_input_and_cleanup(self):
        root = Path("isolated")
        clip = root / "media" / "clip.y4m"
        fixture = root / "fixture"
        binary = Path("iris.exe")
        env = {"SYSTEMROOT": "windows"}
        for stage in ("exercise", "private", "reopen"):
            with self.subTest(stage=stage), patch.object(probe.subprocess, "Popen") as launch, \
                    patch.object(probe.profile, "_command") as command:
                player = launch.return_value
                player.pid = 42
                player.wait.return_value = 0
                player.poll.return_value = None
                command.return_value = transcript(stage, 77)
                with self.assertRaisesRegex(RuntimeError, "observation"):
                    probe.window(binary, root, env, fixture, stage)
                expected = ["--private-window"] if stage == "private" else ["--dev-profile", fixture]
                self.assertEqual(launch.call_args.args[0], [binary, *expected, clip])
                self.assertEqual(command.call_args.args[2], dict(env, IRIS_UIA_PID="42", IRIS_UIA_M2="1"))
                self.assertNotIn("IRIS_UIA_PID", env)
                player.kill.assert_called_once_with()

    def test_independent_oracles_match_expected_private_and_reopen_transcripts(self):
        self.assertEqual(probe.expected("private"), PRIVATE_ORACLE)
        self.assertEqual(probe.expected("reopen"), REOPEN_ORACLE)
        probe.profile.base._compare(42, "".join(f"42 {r}\n" for r in PRIVATE_ORACLE), probe.expected("private"))
        probe.profile.base._compare(42, "".join(f"42 {r}\n" for r in REOPEN_ORACLE), probe.expected("reopen"))

    def test_window_handles_clean_exit_nonzero_timeout_and_temp_profile_residue(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            fixture = root / "fixture"
            binary = root / "iris.exe"
            env = {"SYSTEMROOT": "windows"}

            # Clean exit across all 3 stages never kills the exited player.
            for stage in ("exercise", "private", "reopen"):
                with self.subTest(ok_stage=stage), patch.object(probe.subprocess, "Popen") as launch, \
                        patch.object(probe.profile, "_command", return_value=transcript(stage, 42)):
                    player = launch.return_value
                    player.pid = 42
                    player.wait.return_value = 0
                    player.poll.return_value = 0
                    probe.window(binary, root, env, fixture, stage)
                    player.kill.assert_not_called()

            # Non-zero player exit code is rejected even with valid transcript.
            with patch.object(probe.subprocess, "Popen") as launch, \
                    patch.object(probe.profile, "_command", return_value=transcript("reopen", 42)):
                player = launch.return_value
                player.pid = 42
                player.wait.return_value = 1
                player.poll.return_value = 1
                with self.assertRaisesRegex(RuntimeError, "failed to exit"):
                    probe.window(binary, root, env, fixture, "reopen")

            # Player wait timeout raises staged timeout and kills still-running child.
            with patch.object(probe.subprocess, "Popen") as launch, \
                    patch.object(probe.profile, "_command", return_value=transcript("reopen", 42)):
                player = launch.return_value
                player.pid = 42
                player.wait.side_effect = [subprocess.TimeoutExpired("iris.exe", 3), 0]
                player.poll.return_value = None
                with self.assertRaisesRegex(RuntimeError, "reopen account window timed out"):
                    probe.window(binary, root, env, fixture, "reopen")
                player.kill.assert_called_once_with()

            # Unreleased iris-next-dev-* directory fails closed.
            leak = root / "iris-next-dev-leftover"
            leak.mkdir()
            with patch.object(probe.subprocess, "Popen") as launch, \
                    patch.object(probe.profile, "_command", return_value=transcript("private", 42)):
                player = launch.return_value
                player.pid = 42
                player.wait.return_value = 0
                player.poll.return_value = 0
                with self.assertRaisesRegex(RuntimeError, "temporary profile not released"):
                    probe.window(binary, root, env, fixture, "private")

    def test_run_enforces_platform_binary_isolation_and_final_inspect(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            binary = root / "iris.exe"
            binary.write_bytes(b"mz")
            non_exe = root / "iris.bin"
            non_exe.write_bytes(b"elf")

            with patch.object(probe.sys, "platform", "darwin"):
                with self.assertRaisesRegex(RuntimeError, "Windows desktop"):
                    probe.run(binary)

            with patch.object(probe.sys, "platform", "win32"):
                with self.assertRaisesRegex(RuntimeError, "devtools executable"):
                    probe.run(non_exe)
                with patch.object(probe.restart, "environment", return_value={}):
                    with self.assertRaisesRegex(RuntimeError, "system directory"):
                        probe.run(binary)

            # Dirty initial fixture is rejected before launching any window.
            with patch.object(probe.sys, "platform", "win32"), \
                    patch.object(probe.restart, "environment", return_value={"SYSTEMROOT": "C:\\Windows"}), \
                    patch.object(probe.profile, "_write_media"), \
                    patch.object(probe.profile, "_inspect", return_value={"revision": 0, "library": 1, "progress": 0, "layout": False}), \
                    patch.object(probe, "window") as win:
                with self.assertRaisesRegex(RuntimeError, "empty fixture"):
                    probe.run(binary)
                win.assert_not_called()

            # Happy path runs exercise -> private -> reopen and checks snapshot + final inspect.
            stages = []
            inspects = [
                {"revision": 0, "library": 0, "progress": 0, "layout": False},
                {"revision": 1, "library": 0, "progress": 0, "layout": True},
                {"revision": 1, "library": 0, "progress": 0, "layout": True},
                {"revision": 1, "library": 0, "progress": 0, "layout": True},
            ]
            out = io.StringIO()
            with patch.object(probe.sys, "platform", "win32"), \
                    patch.object(probe.restart, "environment", return_value={"SYSTEMROOT": "C:\\Windows"}), \
                    patch.object(probe.profile, "_write_media"), \
                    patch.object(probe.profile, "_inspect", side_effect=inspects) as inspect_mock, \
                    patch.object(probe.profile, "_snapshot", side_effect=[{"a": 1}, {"a": 1}]), \
                    patch.object(probe, "window", side_effect=lambda _b, _r, _e, _f, st: stages.append(st)), \
                    contextlib.redirect_stdout(out):
                probe.run(binary)
            self.assertEqual(stages, ["exercise", "private", "reopen"])
            self.assertEqual([c.args[4] for c in inspect_mock.call_args_list],
                             ["init", "inspect", "inspect", "inspect"])
            self.assertIn("Verified guest mode", out.getvalue())

            # Private window mutating snapshot on disk fails closed.
            with patch.object(probe.sys, "platform", "win32"), \
                    patch.object(probe.restart, "environment", return_value={"SYSTEMROOT": "C:\\Windows"}), \
                    patch.object(probe.profile, "_write_media"), \
                    patch.object(probe.profile, "_inspect", side_effect=[
                        {"revision": 0, "library": 0, "progress": 0, "layout": False},
                        {"revision": 1, "library": 0, "progress": 0, "layout": True},
                    ]), \
                    patch.object(probe.profile, "_snapshot", side_effect=[{"a": 1}, {"a": 2}]), \
                    patch.object(probe, "window"):
                with self.assertRaisesRegex(RuntimeError, "private window changed"):
                    probe.run(binary)

            # Final inspect detecting unexpected library write after reopen fails closed.
            with patch.object(probe.sys, "platform", "win32"), \
                    patch.object(probe.restart, "environment", return_value={"SYSTEMROOT": "C:\\Windows"}), \
                    patch.object(probe.profile, "_write_media"), \
                    patch.object(probe.profile, "_inspect", side_effect=[
                        {"revision": 0, "library": 0, "progress": 0, "layout": False},
                        {"revision": 1, "library": 0, "progress": 0, "layout": True},
                        {"revision": 1, "library": 0, "progress": 0, "layout": True},
                        {"revision": 1, "library": 2, "progress": 0, "layout": True},
                    ]), \
                    patch.object(probe.profile, "_snapshot", side_effect=[{"a": 1}, {"a": 1}]), \
                    patch.object(probe, "window"):
                with self.assertRaisesRegex(RuntimeError, "unexpected profile state"):
                    probe.run(binary)


if __name__ == "__main__":
    unittest.main()
