"""Offline counterexamples for the ordinary Windows recovery probe."""
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch

if __package__:
    from . import probe_recovery_uia as probe
    from . import test_profile_restart as samples
else:
    import probe_recovery_uia as probe
    import test_profile_restart as samples


PROMPT = """\
dialog ControlType.Window 连续两次未能启动 background=hidden
startup-safe ControlType.Button 进入安全模式 focus=True
startup-retry ControlType.Button 重试普通启动 focus=False
startup-cancel ControlType.Button 退出 focus=False
"""
TAB_RETRY = "startup-retry ControlType.Button 重试普通启动 focus=True\n"
TAB_CANCEL = "startup-cancel ControlType.Button 退出 focus=True\n"
SAFE = "launch-mode ControlType.StatusBar 安全模式（播放与修复） observed\n"
PLAYING = "transport ControlType.Button 暂停 focus=True\n"
PAUSED = "transport ControlType.Button 播放 focus=True\n"
POSITION = "position ControlType.Slider 播放进度 focus=True\n"
UNFOCUSED = "transport ControlType.Button 播放 focus=False\n"
SEEK = "position ControlType.Slider 播放进度 0/1.5/10\n" + POSITION + UNFOCUSED
LIVE = PLAYING + PAUSED + SEEK
STAGES = {
    "cancel": PROMPT + TAB_RETRY + TAB_CANCEL + "invoked startup-cancel\nnodes removed\n",
    "safe": PROMPT + "invoked startup-safe\nretired prompt rejected\n" + SAFE + LIVE + "live 702\n",
    "retry": PROMPT + TAB_RETRY + "invoked startup-retry\nretired prompt rejected\n" + LIVE + "live 702\n",
    "reopen": LIVE + "live 702\n",
    "cli": SAFE + LIVE + "live 702\n",
}


def transcript(stage, pid=42):
    return "".join(f"{pid} {row}\n" for row in STAGES[stage].splitlines())


def repair_transcript(goal, pid=42):
    row_id, label = {
        "suspend": ("repair-1", "停用 demo.viewer 0.0.1"),
        "settings": ("repair-0", "隔离损坏的 settings.toml"),
        "layout": ("repair-0", "隔离损坏的 window-layout.json"),
    }[goal]
    rows = [
        *PROMPT.splitlines(),
        "invoked startup-safe",
        "retired prompt rejected",
        SAFE.strip(),
        PLAYING.strip(),
        PAUSED.strip(),
        "position ControlType.Slider 播放进度 0/1.5/10",
        "open-palette ControlType.Button 命令面板 focus=True",
        "dialog ControlType.Window 命令面板 background=hidden",
        "palette-search ControlType.Edit 搜索命令和设置 focus=True",
        "text 修复启动",
        "palette-repairs ControlType.Button 检查并修复启动问题 focus=True",
        "dialog ControlType.Window 检查并修复启动问题 background=hidden",
        "palette-search ControlType.Edit 搜索命令和设置 focus=True",
        f"text {label}",
        f"{row_id} ControlType.Button {label} focus=True",
        "dialog ControlType.Window 核对修复 background=hidden",
        "palette-cancel ControlType.Button 取消 focus=True",
        "palette-apply ControlType.Button 确认修复 focus=True",
        "media-status ControlType.StatusBar 已修复。请退出后正常启动。 observed",
        SAFE.strip(),
        PAUSED.strip(),
        "nodes removed",
    ]
    return "".join(f"{pid} {row}\n" for row in rows)


class RecoveryReceipts(unittest.TestCase):
    def test_repair_checks_the_owned_list_and_the_confirmation_document(self):
        script = probe.repair_helper()
        self.assertIn("Get-ProfileDialog '检查并修复启动问题'", script)
        self.assertIn("Get-ProfileDialog '核对修复'", script)
        self.assertIn("Assert-IrisOwner $doc", script)
        self.assertIn("Get-IrisTab 'palette-apply' '确认修复'", script)
        self.assertIn("Test-IrisStatus 'media-status' '已修复。请退出后正常启动。'", script)
        self.assertIn("Test-IrisRange 'position' 1.5 $true", script)
        self.assertNotIn("Start-Sleep -Seconds", script)
        for forbidden in ("RootElement", "FromPoint", "SendKeys", "SetForegroundWindow",
                          "Start-Process", "Get-Process", "IRIS_UIA_LIVE =", "Invoke-ProfileButton"):
            self.assertNotIn(forbidden, script)
        for check in ("GetProcessById([int]$env:IRIS_UIA_PID)", "$player.MainWindowHandle -ne $handle",
                      "$node.Current.ProcessId -ne $player.Id", "$window.Current.ProcessId -ne $player.Id",
                      "Active($handle, $player.Id)", "$id -cnotin 'transport','startup-safe'"):
            self.assertIn(check, script)
        self.assertLess(len(subprocess.list2cmdline([script]).encode("utf-16-le")) // 2, 31000)
        with patch.object(probe.profile, "helper", return_value="changed helper"):
            with self.assertRaises(RuntimeError):
                probe.repair_helper()

    def test_validate_repair_requires_complete_ordered_steps_and_never_raises_index_error(self):
        for goal, (row_id, label) in (
            ("suspend", ("repair-1", "停用 demo.viewer 0.0.1")),
            ("settings", ("repair-0", "隔离损坏的 settings.toml")),
            ("layout", ("repair-0", "隔离损坏的 window-layout.json")),
        ):
            report = repair_transcript(goal, pid=42)
            probe.validate_repair(42, goal, report)
            self.assertIn(f"42 {row_id} ControlType.Button {label} focus=True\n", report)
            for bad in ("", "42 nodes removed\n", report.replace("42 ", "7 ", 1),
                        report.replace("已修复。请退出后正常启动。", "未修复", 1)):
                with self.subTest(goal=goal, bad=bad[:32]), self.assertRaises(RuntimeError):
                    probe.validate_repair(42, goal, bad)
        with self.assertRaises(RuntimeError):
            probe.validate_repair(42, "unknown", repair_transcript("suspend", pid=42))

    def test_ordered_observations_belong_to_one_player(self):
        for stage in STAGES:
            report = transcript(stage)
            self.assertEqual(probe.validate(42, stage, report), None if stage == "cancel" else 702)
            rows = report.splitlines()
            for index, row in enumerate(rows):
                for changed in ([], [row, row], [row.replace("42 ", "7 ", 1)]):
                    with self.subTest(stage=stage, index=index), self.assertRaises(RuntimeError):
                        probe.validate(42, stage, "\n".join(rows[:index] + changed + rows[index + 1:]))

    def test_misleading_action_or_result_cannot_pass(self):
        for stage, before, after in (
            ("cancel", "连续两次未能启动", "无法读取启动记录"),
            ("cancel", "background=hidden", "background=visible"),
            ("cancel", "nodes removed", "live 72"),
            ("safe", "focus=True", "focus=False"),
            ("safe", "startup-safe", "startup-retry"),
            ("safe", "安全模式（播放与修复）", "隐私窗口（实验）"),
            ("safe", "invoked startup-safe", "invoked startup-retry"),
            ("safe", "retired prompt rejected", "retired prompt accepted"),
            ("retry", "重试普通启动", "进入安全模式"),
            ("retry", "ControlType.Button", "ControlType.Text"),
            ("retry", "0/1.5/10", "0/0/10"),
            ("retry", "live 702", "live 0"),
            ("reopen", "live 702", "live 9223372036854775808"),
        ):
            with self.subTest(stage=stage, before=before), self.assertRaises(RuntimeError):
                probe.validate(42, stage, transcript(stage).replace(before, after, 1))
        for stage, wrong in (("safe", "cli"), ("retry", "safe"), ("reopen", "retry"),
                             ("cli", "reopen"), ("unknown", "reopen")):
            with self.subTest(stage=stage), self.assertRaises(RuntimeError):
                probe.validate(42, stage, transcript(wrong))

    def test_transport_focus_must_move_to_position_only_after_pausing(self):
        for stage in ("safe", "cli", "retry", "reopen"):
            for before, after in (
                (PLAYING, PLAYING.replace("True", "False")),
                (PAUSED, UNFOCUSED),
                (POSITION, POSITION.replace("True", "False")),
                (POSITION, PAUSED),
                (UNFOCUSED, PAUSED),
                (UNFOCUSED, UNFOCUSED.replace("播放", "暂停")),
            ):
                changed = transcript(stage).replace(before, after)
                self.assertNotEqual(changed, transcript(stage))
                with self.subTest(stage=stage, before=before), self.assertRaises(RuntimeError):
                    probe.validate(42, stage, changed)

    def test_only_the_still_owned_window_may_be_used(self):
        opening, closing = probe.helper(), probe.helper(closing=True)
        for script in opening, closing:
            for forbidden in ("RootElement", "FromPoint", "SendKeys", "SetForegroundWindow",
                              "Start-Process", "Get-Process", "IRIS_UIA_LIVE =", "Invoke-ProfileButton"):
                self.assertNotIn(forbidden, script)
            for check in ("GetProcessById([int]$env:IRIS_UIA_PID)", "$player.MainWindowHandle -ne $handle",
                          "$node.Current.ProcessId -ne $player.Id", "$window.Current.ProcessId -ne $player.Id",
                          "Active($handle, $player.Id)", "Get-IrisFocus 'transport' '播放'"):
                self.assertIn(check, script)
        self.assertNotIn("CloseMainWindow", opening)
        self.assertIn("$next -ne $previous", opening)
        self.assertIn("Find-IrisNode $chosen $dialog", opening)
        self.assertIn("!$peer.Equals($button)", opening)
        self.assertIn("Get-IrisFocus 'startup-safe' '进入安全模式' $false $dialog", opening)
        self.assertIn("$id -cnotin 'transport','startup-safe'", opening)
        self.assertIn("Test-IrisRetired 'prompt'", opening)
        self.assertIn("if (!$script:foreground -or !$env:IRIS_UIA_LIVE", closing)
        self.assertIn("Get-IrisFocus 'position' '播放进度' $false", closing)
        self.assertIn("$handle.ToInt64() -ne [long]$env:IRIS_UIA_LIVE", closing)
        self.assertIn("Assert-IrisOwner $window\n    if (!$player.CloseMainWindow()", closing)
        self.assertNotIn("Invoke-IrisButton $button\n        [Console]::WriteLine", closing)
        with patch.object(probe.profile, "helper", return_value="changed helper"):
            with self.assertRaises(RuntimeError):
                probe.helper()

    def test_focus_timeout_classification_is_read_only_and_preserves_each_wait(self):
        for script in probe.helper(), probe.helper(closing=True):
            self.assertIn("Wait-Iris ($id + '-focus') { $node.Current.HasKeyboardFocus }", script)
            self.assertEqual(script.count("$node.SetFocus()"), 1)
            self.assertIn("$_.Exception.Message -ceq 'timed out'", script)
            self.assertIn("$script:stage = Get-RecoveryFocusFailure $node $move $id", script)
            diagnostic = script.split("function Get-RecoveryFocusFailure", 1)[1].split("\n    }\n", 1)[0]
            for check in ("$window.FindAll($scope, $condition)", "Assert-IrisOwner $peers[0]",
                          "Assert-IrisOwner $fresh", "$player.MainWindowHandle -ne $handle",
                          "$window.Current.ProcessId -ne $player.Id", "$requested.Equals($expected)"):
                self.assertIn(check, diagnostic)
            for action in ("SetFocus(", "Invoke(", "Send-IrisKey", "FocusedElement",
                           "WriteLine", "return $fresh.", "return $peers"):
                self.assertNotIn(action, diagnostic)
        guarded = probe.MAIN.split("$script:focusStep = 'invoke'", 1)[1]
        pause = guarded.index("Pause-IrisTrack")
        seek = guarded.index("Test-IrisRange 'position' 1.5 $true")
        post_seek = guarded.index("$script:focusStep = 'seek'")
        before_disconnect = guarded.index("Get-IrisFocus 'position' '播放进度' $false")
        handoff = guarded.index("exit 0")
        recheck = guarded.index("$script:focusStep = 'close'")
        self.assertTrue(pause < seek < post_seek < before_disconnect < handoff)
        self.assertTrue(recheck < guarded.index("Test-IrisRange 'position' 1.5 $false") < before_disconnect)
        self.assertNotIn("Get-IrisFocus 'position' '播放进度' $true", guarded)
        self.assertNotIn("Get-IrisFocus 'transport'", guarded)
        self.assertIn("$pause.Current.HasKeyboardFocus", guarded)

    def test_only_anonymous_focus_failure_reaches_the_watchdog(self):
        with patch.object(subprocess, "CREATE_NO_WINDOW", 0x08000000, create=True), \
                patch.object(subprocess, "run") as command:
            for phase in ("set", "invoke", "seek", "close"):
                detail = f"UIA focus-{phase}-front-same-play-position line 52 RuntimeException"
                command.return_value = subprocess.CompletedProcess([], 1, "private title", detail)
                with self.assertRaises(RuntimeError) as failure:
                    probe.profile._command([], None, {}, 40)
                self.assertEqual(str(failure.exception), detail)
                command.return_value.stderr += "\nprivate title"
                with self.assertRaises(RuntimeError) as redacted:
                    probe.profile._command([], None, {}, 40)
                self.assertEqual(str(redacted.exception), "profile helper failed (exit 1)")


class RecoveryProfile(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        env = probe.profile.base.environment("windows", self.root, dict(
            SYSTEMROOT="Windows", IRIS_UIA_PID="7", IRIS_UIA_LIVE="10", IRIS_PROFILE="foreign",
        ))
        self.driver = probe.Recovery(self.root / "player.exe", self.root, env)
        self.marker = self.driver.selected / "startup-attempts"
        self.settings = self.driver.selected / "settings.toml"

    def simulate_start(self, counts=(1, 2), *, rejection=None, dev=False):
        attempts = iter(counts)

        def command(*args, rejected=False):
            if args == ("--profile-dir", self.driver.parent, "--init-profile"):
                self.assertFalse(rejected)
                samples.RestartTests.create_reader_sample(self.driver.selected)
                return b"iris-next: profile initialized\n"
            if args == ("--probe-profile", self.driver.selected, "inspect"):
                self.assertTrue(rejected)
                return b"temporary profile selection rejected" if dev else b"usage: iris [options]"
            if args == ("--profile-dir", self.driver.parent, "--verify-profile"):
                self.assertFalse(self.settings.exists())
                self.assertFalse(rejected)
                return b"iris-next: profile verified\n"
            self.assertEqual(args, ("--profile-dir", self.driver.parent))
            self.assertTrue(rejected)
            self.assertEqual(self.settings.read_bytes(), b"[broken")
            count = next(attempts)
            if count is not None:
                self.marker.write_bytes(b"iris-next-start-v1\n%d\n" % count)
            return rejection or b"iris-next-dev: selected profile preferences or layout cannot be read\n"

        with patch.object(self.driver, "run", side_effect=command) as calls:
            self.driver.fail_twice()
            self.assertEqual(calls.call_count, 6)

    def test_counter_must_come_from_two_rejected_starts(self):
        self.simulate_start()
        self.assertFalse(self.settings.exists())
        self.driver.record(2)
        self.assertEqual((self.root / "invalid.toml").read_bytes(), b"[broken")
        for bad in (b"", b"iris-next-start-v1\n2", b"iris-next-start-v1\n2\nextra", b"2\n", b"new" * 200):
            self.marker.write_bytes(bad)
            with self.subTest(bad=bad), self.assertRaises(RuntimeError):
                self.driver.record(2)
        os.link(self.marker, self.root / "alias")
        with self.assertRaisesRegex(RuntimeError, "unexpected link"):
            self.driver.record(2)

    def test_never_reuse_an_existing_selection(self):
        self.driver.parent.mkdir()
        sentinel = self.driver.parent / "keep"
        sentinel.write_bytes(b"keep")
        with patch.object(self.driver, "run") as command, self.assertRaises(FileExistsError):
            self.driver.fail_twice()
        command.assert_not_called()
        self.assertEqual(sentinel.read_bytes(), b"keep")

    def test_early_prompt_wrong_cause_or_missing_increment_cannot_pass(self):
        for params in ({"counts": (None, 2)}, {"counts": (2, 2)}, {"counts": (1, None)}, {"counts": (1, 0)},
                       {"rejection": b"iris-next-dev: selected profile already in use\n"}, {"dev": True}):
            with self.subTest(params=params), tempfile.TemporaryDirectory() as temp:
                self.driver.root = Path(temp).resolve()
                self.marker = self.driver.selected / "startup-attempts"
                self.settings = self.driver.selected / "settings.toml"
                with self.assertRaises(RuntimeError):
                    self.simulate_start(**params)

    def prepare_window(self):
        self.simulate_start()
        self.player = MagicMock(pid=42)
        self.player.poll.return_value = None
        self.player.wait.return_value = 0
        self.spawn = self.enterContext(patch.object(subprocess, "Popen", return_value=self.player))
        self.command = self.enterContext(patch.object(probe.profile, "_command"))
        self.verify = self.enterContext(patch.object(self.driver, "run"))
        self.verify.return_value = b"iris-next: profile verified\n"

    def report(self, stage, *, tamper=False):
        def command(args, root, env, timeout):
            self.assertEqual(root, self.root)
            self.assertEqual(env["IRIS_UIA_PID"], "42")
            self.assertEqual(env["IRIS_UIA_STAGE"], stage)
            self.assertNotIn("IRIS_PROFILE", env)
            self.assertIn("-NoProfile", args)
            if "IRIS_UIA_LIVE" not in env:
                return transcript(stage)
            self.assertEqual(env["IRIS_UIA_LIVE"], "702")
            self.player.poll.return_value = 0
            if tamper:
                (self.driver.selected / "leak").write_bytes(b"x")
            close = (SAFE if stage in ("safe", "cli") else "") + SEEK + "nodes removed\n"
            return "".join(f"42 {row}\n" for row in close.splitlines())
        self.command.side_effect = command

    def test_safe_and_cli_do_not_hold_the_writer_or_modify_data(self):
        self.prepare_window()
        for stage in ("safe", "cli"):
            self.player.poll.return_value = None
            self.report(stage)
            self.driver.window(stage)
            args = ["--safe-mode"] if stage == "cli" else ["--profile-dir", self.driver.parent]
            self.assertEqual(self.spawn.call_args.args[0], [self.driver.binary, *args, self.root / "clip.y4m"])
        self.assertEqual(self.verify.call_count, 4)
        self.assertTrue(all(not call.kwargs["rejected"] for call in self.verify.call_args_list))
        self.player.kill.assert_not_called()

    def test_retry_requires_zero_while_live_and_a_busy_writer_until_close(self):
        self.prepare_window()
        self.report("retry")
        with self.assertRaisesRegex(RuntimeError, "expected startup count 0"):
            self.driver.window("retry")
        self.marker.write_bytes(b"iris-next-start-v1\n0\n")
        with self.assertRaisesRegex(RuntimeError, "writer ownership"):
            self.driver.window("retry")
        self.verify.side_effect = [b"iris-next-dev: selected profile already in use\n",
                                   b"iris-next: profile verified\n"]
        self.driver.window("retry")
        self.assertEqual([call.kwargs["rejected"] for call in self.verify.call_args_list[-2:]], [True, False])

    def test_unchanged_count_alone_does_not_establish_safe_isolation(self):
        self.prepare_window()
        self.report("safe", tamper=True)
        with self.assertRaisesRegex(RuntimeError, "changed the selected profile"):
            self.driver.window("safe")

    def test_changed_data_while_safe_is_live_fails_before_any_close_action(self):
        self.prepare_window()
        self.report("safe")

        def changed(*args, **kwargs):
            (self.driver.selected / "transient").write_bytes(b"x")
            return b"iris-next: profile verified\n"

        self.verify.side_effect = changed
        with self.assertRaisesRegex(RuntimeError, "safe playback changed"):
            self.driver.window("safe")
        self.command.assert_called_once()

    def test_closing_receipt_requires_the_same_pid_and_timeline(self):
        self.prepare_window()
        close = SAFE + SEEK + "nodes removed\n"
        rows = "".join(f"42 {row}\n" for row in close.splitlines())
        for changed in (rows.replace("42 ", "7 ", 1), rows.replace("1.5", "0"), rows.replace("播放", "暂停"),
                        rows.replace(POSITION, PAUSED), rows.replace(UNFOCUSED, PAUSED),
                        rows.replace("focus=True", "focus=False")):
            self.command.side_effect = [transcript("safe"), changed]
            with self.subTest(changed=changed), self.assertRaises(RuntimeError):
                self.driver.window("safe")

    def test_helper_failure_kills_only_the_child_and_does_not_accept_cancel(self):
        self.prepare_window()
        self.command.side_effect = RuntimeError("watchdog")
        with self.assertRaisesRegex(RuntimeError, "watchdog"):
            self.driver.window("safe")
        self.player.kill.assert_called_once_with()
        self.player.wait.assert_called_once_with(timeout=5)
        self.command.side_effect = None
        self.command.return_value = transcript("cancel")
        self.player.wait.return_value = 1
        with self.assertRaisesRegex(RuntimeError, "abnormal player exit"):
            self.driver.window("cancel")

    def _simulate_repair_goal(self, goal, *, mutate=None):
        selected = self.driver.selected
        if goal == "suspend":
            selection = selected / "plugins" / "demo.viewer.json"
            data = json.loads(selection.read_text(encoding="ascii"))
            data["suspended"] = True
            selection.write_text(json.dumps(data), encoding="ascii")
        elif goal == "settings":
            quarantine = selected / "recovery-1"
            quarantine.mkdir(exist_ok=True)
            (selected / "settings.toml").rename(quarantine / "settings.toml")
        elif goal == "layout":
            quarantine = selected / "recovery-2"
            quarantine.mkdir(exist_ok=True)
            (selected / "window-layout.json").rename(quarantine / "window-layout.json")
        if mutate:
            mutate(goal, selected)

    def test_repair_suspends_plugin_preserves_originals_and_verifies_profile(self):
        self.prepare_window()
        goals = []

        def fake_command(args, root, env, timeout):
            goal = env["IRIS_UIA_REPAIR"]
            goals.append(goal)
            self._simulate_repair_goal(goal)
            self.player.poll.return_value = 0
            return repair_transcript(goal, pid=42)

        self.command.side_effect = fake_command
        self.verify.side_effect = [
            b"iris-next-dev: selected profile preferences or layout cannot be read\n",
            b"iris-next: profile verified\n",
        ]
        self.driver.repair()
        self.assertEqual(goals, ["suspend", "settings", "layout"])
        self.assertEqual((self.driver.selected / "work.txt").read_bytes(), b"keep")
        saved, = self.driver.selected.glob("recovery-*/settings.toml")
        self.assertEqual(saved.read_bytes(), b"[broken")
        self.assertFalse((self.driver.selected / "settings.toml").exists())
        saved_layout, = self.driver.selected.glob("recovery-*/window-layout.json")
        self.assertEqual(saved_layout.read_bytes(), b"{")
        self.assertFalse((self.driver.selected / "window-layout.json").exists())
        self.player.kill.assert_not_called()

    def test_repair_rejects_empty_truncated_timeout_nonzero_residue_and_tampered_files(self):
        # Empty output, last-line-only output, non-zero exit, and wait timeout all fail with RuntimeError.
        for label, cmd_result, wait_result, pattern in (
            ("empty", "", 0, "missing or duplicated Windows UIA observations"),
            ("truncated", "42 nodes removed\n", 0, "missing or duplicated Windows UIA observations"),
            ("nonzero", repair_transcript("suspend", pid=42), 1, "repair window failed to close"),
            ("timeout", repair_transcript("suspend", pid=42),
             subprocess.TimeoutExpired("player.exe", 3), "repair suspend player timed out"),
        ):
            with self.subTest(case=label), tempfile.TemporaryDirectory() as temp:
                self.root = Path(temp).resolve()
                env = probe.profile.base.environment("windows", self.root, dict(SYSTEMROOT="Windows"))
                self.driver = probe.Recovery(self.root / "player.exe", self.root, env)
                self.marker = self.driver.selected / "startup-attempts"
                self.settings = self.driver.selected / "settings.toml"
                self.prepare_window()
                self.command.return_value = cmd_result
                if isinstance(wait_result, Exception):
                    self.player.wait.side_effect = [wait_result, 0]
                else:
                    self.player.wait.return_value = wait_result
                with self.assertRaisesRegex(RuntimeError, pattern):
                    self.driver.repair()
                self.player.kill.assert_called_once_with()

        # Leftover iris-next-dev-* directory fails closed after repair closes.
        with tempfile.TemporaryDirectory() as temp:
            self.root = Path(temp).resolve()
            env = probe.profile.base.environment("windows", self.root, dict(SYSTEMROOT="Windows"))
            self.driver = probe.Recovery(self.root / "player.exe", self.root, env)
            self.marker = self.driver.selected / "startup-attempts"
            self.settings = self.driver.selected / "settings.toml"
            self.prepare_window()

            def leak_dir(_args, _root, env, _timeout):
                self._simulate_repair_goal(env["IRIS_UIA_REPAIR"])
                (self.root / "iris-next-dev-leak").mkdir()
                self.player.poll.return_value = 0
                return repair_transcript(env["IRIS_UIA_REPAIR"], pid=42)

            self.command.side_effect = leak_dir
            with self.assertRaisesRegex(RuntimeError, "unreleased temporary profile"):
                self.driver.repair()

        # Touching work.txt or settings.toml during suspend fails closed.
        for tamper_kind, pattern in (("work", "work changed"), ("settings", "suspension touched settings")):
            with self.subTest(tamper=tamper_kind), tempfile.TemporaryDirectory() as temp:
                self.root = Path(temp).resolve()
                env = probe.profile.base.environment("windows", self.root, dict(SYSTEMROOT="Windows"))
                self.driver = probe.Recovery(self.root / "player.exe", self.root, env)
                self.marker = self.driver.selected / "startup-attempts"
                self.settings = self.driver.selected / "settings.toml"
                self.prepare_window()

                def mutate(goal, selected):
                    if goal == "suspend" and tamper_kind == "work":
                        (selected / "work.txt").write_bytes(b"corrupted")
                    elif goal == "suspend" and tamper_kind == "settings":
                        (selected / "settings.toml").write_bytes(b"rewritten")

                def fake_cmd(_args, _root, env, _timeout):
                    self._simulate_repair_goal(env["IRIS_UIA_REPAIR"], mutate=mutate)
                    self.player.poll.return_value = 0
                    return repair_transcript(env["IRIS_UIA_REPAIR"], pid=42)

                self.command.side_effect = fake_cmd
                with self.assertRaisesRegex(RuntimeError, pattern):
                    self.driver.repair()

    def test_exercise_and_run_cover_full_sequence_identity_guard_and_platform_check(self):
        self.simulate_start()
        identity = (self.driver.selected / "profile.id").read_bytes()
        events = []
        with patch.object(self.driver, "fail_twice", return_value=identity), \
                patch.object(probe.profile.base, "write_clip") as clip, \
                patch.object(self.driver, "repair", side_effect=lambda: events.append("repair")), \
                patch.object(self.driver, "window", side_effect=lambda st: events.append(st)):
            self.driver.exercise()
        clip.assert_called_once_with(self.root / "clip.y4m")
        self.assertEqual(events, ["cancel", "safe", "cli", "repair", "retry", "reopen"])

        # Changing profile.id mid-recovery fails closed.
        def tamper_identity(stage):
            if stage == "safe":
                (self.driver.selected / "profile.id").write_bytes(b"different-id\n")

        with patch.object(self.driver, "fail_twice", return_value=identity), \
                patch.object(probe.profile.base, "write_clip"), \
                patch.object(self.driver, "repair"), \
                patch.object(self.driver, "window", side_effect=tamper_identity):
            with self.assertRaisesRegex(RuntimeError, "changed the selected identity"):
                self.driver.exercise()

        # probe.run() rejects non-Windows and invokes Recovery.exercise() on win32.
        binary = self.root / "player.exe"
        binary.write_bytes(b"mz")
        with patch.object(probe.sys, "platform", "darwin"):
            with self.assertRaisesRegex(RuntimeError, "Windows desktop"):
                probe.run(binary)
        out = io.StringIO()
        with patch.object(probe.sys, "platform", "win32"), \
                patch.object(probe.profile.base, "environment", return_value={"SYSTEMROOT": "Windows"}), \
                patch.object(probe.Recovery, "exercise") as exercise_mock, \
                contextlib.redirect_stdout(out):
            probe.run(binary)
        exercise_mock.assert_called_once_with()
        self.assertIn("Verified two failed starts", out.getvalue())


if __name__ == "__main__":
    unittest.main()
