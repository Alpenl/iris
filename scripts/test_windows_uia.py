"""The Windows UIA probe must fail closed, even on hosts with no desktop."""
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch

if __package__:
    from . import probe_windows_uia as probe
else:
    import probe_windows_uia as probe


OBSERVATIONS = """\
42 transport ControlType.Button 暂停 focus=True
42 transport ControlType.Button 播放 focus=True
42 volume ControlType.Slider 音量 0/37/100
42 position ControlType.Slider 播放进度 0/1.5/10
42 jump-time ControlType.Button 跳转到指定时间 focus=True
42 dialog ControlType.Window 跳转到指定时间 background=hidden
42 seek-field ControlType.Edit 跳转时间 focus=True
42 text 时间
42 text 00:08
42 jump-accept ControlType.Button 跳转 focus=True
42 jump-time ControlType.Button 跳转到指定时间 focus=True
42 position ControlType.Slider 播放进度 0/8/10
42 dialog ControlType.Window 跳转到指定时间 background=hidden
42 seek-field ControlType.Edit 跳转时间 focus=True
42 retired cancel rejected
42 jump-cancel ControlType.Button 取消 focus=True
42 jump-time ControlType.Button 跳转到指定时间 focus=True
42 transport ControlType.Button 播放 focus=True
42 transport ControlType.Button 暂停 focus=True
42 clock advanced
42 nodes removed
"""


class WindowsUIATests(unittest.TestCase):
    def test_requires_own_tree_in_order_and_fresh_control_results(self):
        probe.validate(42, OBSERVATIONS)
        rows = OBSERVATIONS.splitlines()
        for index, row in enumerate(rows):
            for replacement in ([], [row, row]):
                with self.subTest(row=row), self.assertRaises(RuntimeError):
                    probe.validate(42, "\n".join(rows[:index] + replacement + rows[index + 1:]))
        for before, after in (
            ("42 transport", "7 transport"), ("ControlType.Button", "ControlType.Text"),
            ("跳转时间", "other-user-data"), ("focus=True", "focus=False"),
            ("background=hidden", "background=visible"), ("0/37/100", "0/37/37"),
            ("0/8/10", "0/1.5/10"), ("text 时间", "text "), ("text 00:08", "text 时间"),
            ("retired cancel rejected", "cancel accepted"), ("nodes removed", "window closed"),
            ("clock advanced", "clock stalled"),
        ):
            with self.subTest(before=before), self.assertRaises(RuntimeError) as error:
                probe.validate(42, OBSERVATIONS.replace(before, after, 1))
            self.assertNotIn(after, str(error.exception))
        with self.assertRaises(RuntimeError):
            probe.validate(42, "iris-probe: backend windows hardware\niris-probe: paused once\n")
        with self.assertRaises(RuntimeError):
            probe.validate(43, OBSERVATIONS)

    def test_host_is_checked_before_starting_any_process(self):
        with patch.object(probe.sys, "platform", "linux"), patch.object(subprocess, "Popen") as spawn:
            with self.assertRaisesRegex(RuntimeError, "Windows"):
                probe.run(Path("does-not-exist"))
            spawn.assert_not_called()

    def setUp(self):
        self.binary = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve() / "iris.exe"
        self.binary.touch()

    def launch(self, *, timeout=False, leaked=False, code=0, output=OBSERVATIONS, helper_code=0, error=""):
        player = MagicMock(pid=42)
        player.poll.return_value = None if (timeout or helper_code or error) else code
        player.wait.return_value = code
        self.player = player

        def automate(command, **kwargs):
            self.assertEqual(kwargs["cwd"], self.root)
            self.assertEqual(kwargs["env"]["IRIS_UIA_PID"], "42")
            self.assertNotIn("IRIS_SETTINGS", kwargs["env"])
            self.assertGreater(kwargs["timeout"], 0)
            self.assertEqual(command[0], self.binary.parent / "System32/WindowsPowerShell/v1.0/powershell.exe")
            self.assertEqual(kwargs["creationflags"], subprocess.CREATE_NO_WINDOW)
            self.assertIn("-NoProfile", command)
            self.assertIn("-NonInteractive", command)
            if timeout:
                raise subprocess.TimeoutExpired(command, kwargs["timeout"])
            if leaked:
                (self.root / "iris-next-dev-stale").mkdir()
            return subprocess.CompletedProcess(command, helper_code, stdout=output, stderr=error)

        def launch_player(command, **kwargs):
            self.root = root = kwargs["cwd"]
            self.assertEqual(command, [self.binary, root / "Iris 红 蓝 #1.y4m"])
            self.assertTrue(command[1].read_bytes().startswith(b"YUV4MPEG2 "))
            for key in ("HOME", "USERPROFILE", "TEMP", "APPDATA", "LOCALAPPDATA"):
                self.assertEqual(Path(kwargs["env"][key]), root)
            self.assertFalse(any(key.startswith("IRIS_") for key in kwargs["env"]))
            return player

        ambient = {"SYSTEMROOT": str(self.binary.parent), "IRIS_UIA_PID": "99", "IRIS_SETTINGS": "real"}
        with patch.dict(probe.os.environ, ambient), patch.object(probe.sys, "platform", "win32"), \
             patch.object(subprocess, "CREATE_NO_WINDOW", 0x08000000, create=True), \
             patch.object(subprocess, "Popen", side_effect=launch_player), \
             patch.object(subprocess, "run", side_effect=automate), \
             patch("builtins.print"):
            probe.run(self.binary)

    def test_isolated_ordinary_launch_and_teardown(self):
        self.launch()
        self.player.wait.assert_called()
        self.player.kill.assert_not_called()
        self.assertFalse(self.root.exists())
        for bad in ({"code": 1}, {"leaked": True}, {"output": ""}):
            with self.subTest(bad=bad), self.assertRaises(RuntimeError):
                self.launch(**bad)
            self.assertFalse(self.root.exists())

    def test_helper_failure_is_redacted_and_reaps_only_the_owned_player(self):
        for error, code in (("private path", 1), ("UIA shutdown line 31 RuntimeException", 1),
                            ("unexpected stderr", 0), ("", 1)):
            with self.subTest(error=error), self.assertRaises(RuntimeError) as failure:
                self.launch(helper_code=code, error=error)
            if error.startswith("UIA "):
                self.assertEqual(str(failure.exception), error)
            else:
                self.assertNotIn("private path", str(failure.exception))
                self.assertNotIn("unexpected stderr", str(failure.exception))
            self.player.kill.assert_called_once_with()
            self.player.wait.assert_called()
            self.assertFalse(self.root.exists())

    def test_stuck_uia_provider_cannot_leave_player_or_profile(self):
        with self.assertRaises(RuntimeError):
            self.launch(timeout=True)
        self.player.kill.assert_called_once_with()
        self.player.wait.assert_called()
        self.assertFalse(self.root.exists())


if __name__ == "__main__":
    unittest.main()
