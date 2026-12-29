"""Offline safety and evidence checks for Windows local feedback."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch

if __package__:
    from . import probe_feedback_uia as probe
else:
    import probe_feedback_uia as probe


def transcript(stage, pid=42):
    return "".join(f"{pid} {row}\n" for row in probe.expected(stage))


class FeedbackUIATests(unittest.TestCase):
    def test_draft_delete_requires_tabbing_past_back_on_the_owned_dialog(self):
        code = probe.helper("delete")
        self.assertLess(code.index("Get-IrisTab 'feedback-back' '返回'"),
                        code.index("Invoke-Feedback 'feedback-delete' '删除已存草稿' $true"))
        body = transcript("delete")
        back = "42 feedback-back ControlType.Button 返回 focus=True\n"
        self.assertEqual(body.count(back), 1)
        with self.assertRaises(RuntimeError):
            probe.validate(42, "delete", body.replace(back, ""))

    def test_evidence_binds_each_step_to_its_stage_owner_and_order(self):
        for stage in ("change", "private", "delete"):
            body = transcript(stage)
            probe.validate(42, stage, body)
            rows = body.splitlines()
            for i, row in enumerate(rows):
                for replace in ([], [row, row], ["43" + row[2:]]):
                    with self.subTest(stage=stage, line=i), self.assertRaises(RuntimeError):
                        probe.validate(42, stage, "\n".join(rows[:i] + replace + rows[i + 1:]))
        for stage, old, new in (
            ("change", "feedback-preview ControlType.Button", "feedback-export ControlType.Button"),
            ("change", "background=hidden", "background=visible"),
            ("change", "feedback-body ControlType.Document", "feedback-body ControlType.Edit"),
            ("change", "focus=True", "focus=False"),
            ("change", "retired save rejected", "retired save accepted"),
            ("change", "retired first-field rejected", "retired first-field accepted"),
            ("change", "key released", "key applied"),
            ("change", "peer activated", "peer missing"),
            ("change", "limit rejected", "limit truncated"),
            ("private", "edit copy export", "edit copy save export"),
            ("private", "隐私窗口（实验）", "普通"),
            ("private", "ordinary text hidden", "ordinary text visible"),
            ("private", "cancel help pick", "cancel help draft pick"),
            ("delete", "已删除本机文字草稿。", "读取失败"),
        ):
            with self.subTest(stage=stage, old=old):
                output = transcript(stage)
                self.assertIn(old, output)
                with self.assertRaises(RuntimeError):
                    probe.validate(42, stage, output.replace(old, new, 1))
        with self.assertRaises(RuntimeError):
            probe.validate(42, "private", transcript("delete"))
        with self.assertRaises(RuntimeError):
            probe.helper("invalid")

    def test_no_picker_clipboard_desktop_or_foreign_window_action(self):
        for stage in ("change", "private", "delete"):
            code = probe.helper(stage)
            self.assertIn("Assert-IrisOwner $button", code)
            self.assertIn("[IrisProbe.Window]::Active($handle, $player.Id)", code)
            self.assertIn("Test-IrisText $field", code)
            self.assertNotRegex(code, r"(?i)RootElement|FocusedElement|SetForegroundWindow|SendKeys|SendInput|"
                                      r"AttachThreadInput|keybd_event|Clipboard|Start-Process|Start-Job|"
                                      r"CopyFromScreen|EnumWindows|FindWindow|GetDesktopWindow")
            self.assertNotRegex(code, r"Send-IrisKey 13\b|Invoke-IrisButton .*pick|Invoke-IrisButton .*export")
            allowed = code.partition("function Invoke-Feedback")[2].partition("function Get-FeedbackStatus")[0]
            self.assertIn("'feedback-preview'", allowed)
            self.assertNotRegex(allowed, r"feedback-(pick|export|copy|source|security|releases|plugin-source)")
            if stage == "private":
                self.assertIn("$node.Current.HelpText", code)
                self.assertIn("[System.Windows.Automation.ValuePattern]::ValueProperty", code)
                self.assertIn("if ($privateMode", allowed)
            if stage == "change":
                self.assertIn("Active(hwnd, pid) && PostMessageW", code)
                self.assertIn("GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern)", code)
            else:
                self.assertNotIn("FeedbackEdge(", code)
                self.assertNotIn("Invoke-Feedback 'new-window'", code)
        with patch.object(probe.profile, "PROFILE", "invalid"):
            with self.assertRaises(RuntimeError):
                probe.helper("change")

    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.binary = root / "iris.exe"
        self.binary.touch()

    def exercise(self, fault=None):
        self.events, self.players = [], []
        fixture = None

        def owned(kwargs):
            env = kwargs["env"]
            self.root = root = kwargs["cwd"]
            self.assertEqual(kwargs["stdin"], subprocess.DEVNULL)
            for key in ("TEMP", "TMP", "TMPDIR", "APPDATA", "LOCALAPPDATA", "USERPROFILE", "HOME"):
                self.assertEqual(Path(env[key]), root)
            self.assertNotIn("IRIS_SETTINGS", env)
            return root

        def launch(command, **kwargs):
            root = owned(kwargs)
            phase = ("change", "private", "delete")[len(self.players)]
            self.events.append(phase)
            args = ["--private-window"] if phase == "private" else ["--dev-profile", fixture]
            self.assertEqual(command, [self.binary, *args, root / "media" / "clip.y4m"])
            self.assertFalse(any(k.startswith("IRIS_") for k in kwargs["env"]))
            self.assertTrue(command[-1].read_bytes().startswith(b"YUV4MPEG2 W96 H64 F10:1 "))
            player = MagicMock(pid=81 + len(self.players))
            player.wait.return_value = 0
            if fault == "stuck":
                player.wait.side_effect = [subprocess.TimeoutExpired(command, 3), 0]
            player.poll.return_value = None if fault in ("timeout", "stuck", "foreground") else 0
            self.players.append(player)
            return player

        def execute(command, **kwargs):
            nonlocal fixture
            root = owned(kwargs)
            self.assertIn(kwargs["timeout"], range(1, 100))
            if command[0] == self.binary:
                _, op, fixture, step = command
                self.assertEqual((op, step), ("--probe-profile", "init"))
                self.assertEqual(fixture.parent, root)
                self.assertRegex(fixture.name, r"^iris-next-restart-[a-f0-9]{32}$")
                self.assertFalse(fixture.exists())
                (fixture / "iris-next").mkdir(parents=True)
                self.events.append(step)
                record = dict(revision=0, layout=False, resume=True, progress=0, library=int(fault == "dirty"))
                return subprocess.CompletedProcess(command, 0, stdout=json.dumps(record), stderr="")
            env = kwargs["env"]
            phase = self.events[-1]
            self.assertEqual(command[0], self.binary.parent / "System32/WindowsPowerShell/v1.0/powershell.exe")
            self.assertEqual(command[1:-1], ["-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command"])
            self.assertLess(len(subprocess.list2cmdline(command).encode("utf-16-le")) // 2, 32767)
            self.assertEqual(command[-1], probe.helper(phase))
            player = self.players[-1]
            self.assertEqual(env["IRIS_UIA_PID"], str(player.pid))
            self.assertEqual(env["IRIS_UIA_M2"], "1")
            if fault == "timeout":
                raise subprocess.TimeoutExpired(command, kwargs["timeout"])
            if fault == "foreground":
                return subprocess.CompletedProcess(command, 1, stdout="", stderr="sensitive-sample")
            if fault == "leak":
                (root / "iris-next-dev-unclean").mkdir()
            draft = fixture / "iris-next" / "feedback-draft.json"
            if phase == "private":
                if fault == "private-write":
                    (fixture / "iris-next" / "side").write_bytes(b"private")
            else:
                record = dict(version=1, profile=82, generation=2 if phase == "change" else 3,
                              author="合成反馈丙" if phase == "change" else None)
                if fault == "bad-body":
                    record["author"] = "sensitive-sample"
                if fault == "double-write":
                    record["generation"] += 1
                if phase == "delete" and fault == "still-saved":
                    record["author"] = "合成反馈丙"
                if phase == "delete" and fault == "wrong-owner":
                    record["profile"] += 1
                draft.write_text(json.dumps(record), encoding="utf-8")
            pid = player.pid + int(fault == "wrong-pid")
            return subprocess.CompletedProcess(command, 0, stdout=transcript(phase, pid), stderr="")

        env = {"SYSTEMROOT": str(self.binary.parent), "IRIS_SETTINGS": "sensitive-sample", "IRIS_UIA_PID": "1"}
        with patch.dict(probe.os.environ, env), patch.object(probe.sys, "platform", "win32"), \
             patch.object(subprocess, "CREATE_NO_WINDOW", 0x08000000, create=True), \
             patch.object(subprocess, "Popen", side_effect=launch), patch.object(subprocess, "run", side_effect=execute), \
             patch("builtins.print"):
            probe.run(self.binary)

    def test_normal_peer_private_and_restart_are_isolated(self):
        self.exercise()
        self.assertEqual(self.events, ["init", "change", "private", "delete"])
        self.assertFalse(self.root.exists())
        for child in self.players:
            child.kill.assert_not_called()
            child.wait.assert_called()

    def test_failures_do_not_expose_the_draft_or_leave_a_process(self):
        for fault in ("dirty", "bad-body", "double-write", "still-saved", "wrong-owner", "private-write",
                      "wrong-pid", "timeout", "stuck", "foreground", "leak"):
            with self.subTest(fault=fault), self.assertRaises(RuntimeError) as caught:
                self.exercise(fault)
            self.assertNotIn("sensitive-sample", str(caught.exception))
            self.assertFalse(self.root.exists())
            if fault == "dirty":
                self.assertFalse(self.players)
            if fault in ("timeout", "stuck", "foreground"):
                self.assertEqual(len(self.players), 1)
                self.players[0].kill.assert_called_once_with()
                self.players[0].wait.assert_called()

    def test_draft_must_contain_only_the_explicitly_saved_text(self):
        root = self.binary.parent
        folder = root / "iris-next"
        folder.mkdir()
        draft = folder / "feedback-draft.json"
        record = dict(version=1, profile=82, generation=2, author="合成反馈丙")
        for change in ({"profile": True}, {"generation": 2.0}, {"version": 2},
                       {"author": "not reviewed"}, {"extra": "sensitive-sample"}):
            draft.write_text(json.dumps(record | change), encoding="utf-8")
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                probe.check_draft(root, 2, "合成反馈丙")
        for body in (" " * 24576 + json.dumps(record), "{", "[]"):
            draft.write_text(body, encoding="utf-8")
            with self.assertRaises(RuntimeError):
                probe.check_draft(root, 2, "合成反馈丙")

    def test_non_windows_fails_before_reading_profiles(self):
        with patch.object(probe.sys, "platform", "linux"), patch.object(subprocess, "Popen") as launch:
            with self.assertRaisesRegex(RuntimeError, "Windows"):
                probe.run(Path("not-real"))
            launch.assert_not_called()


if __name__ == "__main__":
    unittest.main()
