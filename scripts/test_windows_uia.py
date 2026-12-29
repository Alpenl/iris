"""The Windows UIA probe must fail closed, even on hosts with no desktop."""
from pathlib import Path
import struct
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


M2_ROWS = """\
42 transport ControlType.Button 播放 focus=True
42 input-status ControlType.StatusBar 1/2  已选媒体  Iris 红 蓝 #1.y4m observed
42 position ControlType.Slider 播放进度 0/1.5/10
42 open ControlType.Button 打开文件 focus=True
42 transport ControlType.Button 播放 focus=True
42 jump-time ControlType.Button 跳转到指定时间 focus=True
42 position ControlType.Slider 播放进度 focus=True
42 ab-loop-action ControlType.Button 设置 A 点 focus=True
42 volume ControlType.Slider 音量 focus=True
42 volume ControlType.Slider 音量 0/42/100
42 position ControlType.Slider 播放进度 0/1.5/10
42 speed-options ControlType.Button 播放速度设置 focus=True
42 subtitle-settings ControlType.Button 外挂字幕与同步 focus=True
42 audio-output-settings ControlType.Button 音频输出与音效 focus=True
42 audio-settings ControlType.Button 音轨与音画同步 focus=True
42 dialog ControlType.Window 音轨与音画同步 background=hidden
42 audio-option-0 ControlType.Button 开启音量增益（上限 200%） focus=True
42 audio-option-0 ControlType.Button 关闭音量增益（上限 100%） focus=True
42 audio-settings ControlType.Button 音轨与音画同步 focus=True
42 volume ControlType.Slider 音量 0/42/200
42 volume ControlType.Slider 音量 0/137/200
42 volume ControlType.Slider 音量 focus=True
42 speed-options ControlType.Button 播放速度设置 focus=True
42 subtitle-settings ControlType.Button 外挂字幕与同步 focus=True
42 audio-output-settings ControlType.Button 音频输出与音效 focus=True
42 audio-settings ControlType.Button 音轨与音画同步 focus=True
42 dialog ControlType.Window 音轨与音画同步 background=hidden
42 audio-option-0 ControlType.Button 关闭音量增益（上限 100%） focus=True
42 retired audio-close rejected
42 audio-option-0 ControlType.Button 开启音量增益（上限 200%） focus=True
42 audio-settings ControlType.Button 音轨与音画同步 focus=True
42 volume ControlType.Slider 音量 0/100/100
42 volume ControlType.Slider 音量 0/42/100
42 volume ControlType.Slider 音量 focus=True
42 speed-options ControlType.Button 播放速度设置 focus=True
42 subtitle-settings ControlType.Button 外挂字幕与同步 focus=True
42 audio-output-settings ControlType.Button 音频输出与音效 focus=True
42 audio-settings ControlType.Button 音轨与音画同步 focus=True
42 mute ControlType.Button 静音 focus=True
42 mute ControlType.Button 取消静音 focus=True
42 volume ControlType.Slider 音量 0/42/100
42 screen ControlType.Button 全屏 focus=True
42 input-previous ControlType.Button 上一项 focus=True
42 input-next ControlType.Button 下一项 focus=True
42 help-feedback ControlType.Button 帮助与反馈 focus=True
42 new-window ControlType.Button 新建窗口 focus=True
42 gallery ControlType.Button 图库侧栏 focus=True
42 open-palette ControlType.Button 命令面板 focus=True
42 open ControlType.Button 打开文件 focus=True
42 input-next ControlType.Button 下一项 focus=True
42 input-status ControlType.StatusBar 2/2  待选媒体  Iris 章节 #2.mka observed
42 position ControlType.Slider 播放进度 0/1.5/10
42 input-play ControlType.Button 播放 focus=True
42 input-next ControlType.Button 下一项 focus=True
42 input-status ControlType.StatusBar 1/2  已选媒体  Iris 红 蓝 #1.y4m observed
42 input-status ControlType.StatusBar 2/2  已选媒体  Iris 章节 #2.mka observed
42 transport ControlType.Button 暂停 focus=True
42 transport ControlType.Button 播放 focus=True
42 retired transport rejected
42 retired volume rejected
42 retired mute rejected
42 volume ControlType.Slider 音量 0/42/100
42 mute ControlType.Button 取消静音 focus=True
42 mute ControlType.Button 静音 focus=True
42 position ControlType.Slider 播放进度 0/1.5/18
42 chapter-position ControlType.StatusBar 第 1 章，共 3 章 observed
42 position ControlType.Slider 播放进度 focus=True
42 prev-chapter ControlType.Button 上一章节 focus=True
42 next-chapter ControlType.Button 下一章节 focus=True
42 ab-loop-action ControlType.Button 设置 A 点 focus=True
42 volume ControlType.Slider 音量 focus=True
42 chapter-position ControlType.StatusBar 第 2 章，共 3 章 observed
42 position ControlType.Slider 播放进度 0/6/18
42 chapter-position ControlType.StatusBar 第 3 章，共 3 章 observed
42 position ControlType.Slider 播放进度 0/12/18
42 next-chapter ControlType.Button 下一章节 disabled=True
42 prev-chapter ControlType.Button 上一章节 focus=True
42 ab-loop-action ControlType.Button 设置 A 点 focus=True
42 chapter-position ControlType.StatusBar 第 2 章，共 3 章 observed
42 position ControlType.Slider 播放进度 0/6/18
42 ab-loop-action ControlType.Button 设置 B 点 focus=True
42 ab-loop ControlType.StatusBar 区间循环，A 00:06 observed
42 input-status ControlType.StatusBar 1/2  已选媒体  Iris 红 蓝 #1.y4m observed
42 transport ControlType.Button 暂停 focus=True
42 transport ControlType.Button 播放 focus=True
42 retired loop rejected
42 ab-loop ControlType.StatusBar 区间循环，A-B 未设 observed
42 volume ControlType.Slider 音量 0/42/100
42 input-status ControlType.StatusBar 2/2  已选媒体  Iris 章节 #2.mka observed
42 transport ControlType.Button 暂停 focus=True
42 transport ControlType.Button 播放 focus=True
42 retired chapter rejected
42 chapter-position ControlType.StatusBar 第 1 章，共 3 章 observed
42 ab-loop ControlType.StatusBar 区间循环，A-B 未设 observed
"""
M2_OBSERVATIONS = OBSERVATIONS.replace("42 nodes removed", M2_ROWS + "42 nodes removed")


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

    def test_m2_requires_the_complete_original_run_and_each_new_observation_in_order(self):
        probe.validate(42, M2_OBSERVATIONS, m2=True)
        rows = M2_OBSERVATIONS.splitlines()
        for index, row in enumerate(rows):
            with self.subTest(index=index), self.assertRaises(RuntimeError):
                probe.validate(42, "\n".join(rows[:index] + rows[index + 1:]), m2=True)
        for wrong in (OBSERVATIONS, M2_ROWS, M2_OBSERVATIONS + M2_ROWS):
            with self.assertRaises(RuntimeError):
                probe.validate(42, wrong, m2=True)
        with self.assertRaises(RuntimeError):
            probe.validate(42, M2_OBSERVATIONS)

        for before, after in (
            ("42 input-status", "7 input-status"), ("input-play", "input-next"),
            ("取消静音", "静音"), ("0/42/200", "0/42/100"), ("0/100/100", "0/137/100"),
            ("0/137/200", "0/100/200"), ("0/42/100", "0/37/100"),
            ("2/2  待选媒体", "2/2  已选媒体"), ("第 3 章", "第 2 章"),
            ("0/12/18", "0/6/18"), ("disabled=True", "disabled=False"),
            ("区间循环，A-B 未设", "区间循环，A 00:06"), ("StatusBar", "Text"),
            ("retired chapter rejected", "retired chapter accepted"),
        ):
            with self.subTest(before=before), self.assertRaises(RuntimeError):
                probe.validate(42, M2_OBSERVATIONS.replace(before, after, 1), m2=True)
        for left, right in (("speed-options", "subtitle-settings"), ("subtitle-settings", "audio-output-settings"),
                            ("audio-output-settings", "audio-settings"), ("position", "prev-chapter"),
                            ("input-previous", "input-next"), ("help-feedback", "new-window"),
                            ("new-window", "gallery"), ("gallery", "open-palette")):
            first = next(i for i, row in enumerate(rows) if f" {left} " in row and "focus=True" in row)
            second = next(i for i, row in enumerate(rows) if f" {right} " in row and "focus=True" in row)
            shuffled = rows.copy()
            shuffled[first], shuffled[second] = shuffled[second], shuffled[first]
            with self.subTest(left=left), self.assertRaises(RuntimeError):
                probe.validate(42, "\n".join(shuffled), m2=True)

    def test_keys_are_confined_to_the_active_player_and_its_owned_tree(self):
        # The offline suite cannot run a UIA provider. Guard against wiring it
        # to a global keyboard API or an unscoped desktop lookup instead.
        script = probe.UIA
        self.assertNotRegex(script, r"(?i)SendKeys|SendInput|keybd_event|RootElement|FocusedElement|"
                                    r"SetForegroundWindow|AttachThreadInput|GetDesktopWindow|CopyFromScreen")
        self.assertIn("GetForegroundWindow() == hwnd", script)
        self.assertIn("GetWindowThreadProcessId(hwnd, out owner)", script)
        self.assertIn("owner == pid", script)
        self.assertEqual(script.count("PostMessageW(hwnd,"), 2)
        self.assertIn("::PostKey($handle, $player.Id, $key)", script)
        self.assertIn("$script:focused.Current.HasKeyboardFocus", script)
        self.assertIn("$env:IRIS_UIA_M2", script)
        self.assertIn("$oldVolume.SetValue(", script)
        self.assertIn("$oldChapter.Invoke()", script)
        self.assertIn("Send-IrisKey 34", script)
        self.assertIn("Send-IrisKey 33", script)

    def test_m2_pcm_fixture_has_three_chapters_and_no_nonzero_samples(self):
        path = self.binary.with_name("chapters.mka")
        probe.write_chapters(path)
        data = path.read_bytes()
        self.assertTrue(data.startswith(bytes.fromhex("1a45dfa3")))
        self.assertIn(b"matroska", data)
        self.assertIn(b"A_PCM/INT/LIT", data)
        self.assertIn(struct.pack(">d", 18000.0), data)
        self.assertIn(struct.pack(">d", 8000.0), data)
        for seconds in (0, 6, 12):
            self.assertEqual(data.count(b"\x91\x10\0\0\x08" + struct.pack(">Q", seconds * 10**9)), 1)
        blocks = data.split(b"\xa3\x10\0\x06\x44")
        self.assertEqual(len(blocks), 181)
        for index, payload in enumerate(blocks[1:]):
            self.assertEqual(payload, struct.pack(">BhB", 0x81, 100 * index, 0x80) + bytes(1600))
        with self.assertRaises(FileExistsError):
            probe.write_chapters(path)

    def test_host_is_checked_before_starting_any_process(self):
        with patch.object(probe.sys, "platform", "linux"), patch.object(subprocess, "Popen") as spawn:
            with self.assertRaisesRegex(RuntimeError, "Windows"):
                probe.run(Path("does-not-exist"))
            spawn.assert_not_called()

    def setUp(self):
        self.binary = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve() / "iris.exe"
        self.binary.touch()

    def launch(self, *, timeout=False, leaked=False, code=0, output=OBSERVATIONS, helper_code=0, error="", m2=False):
        player = MagicMock(pid=42)
        player.poll.return_value = None if (timeout or helper_code or error) else code
        player.wait.return_value = code
        self.player = player

        def automate(command, **kwargs):
            self.assertEqual(kwargs["cwd"], self.root)
            self.assertEqual(kwargs["env"]["IRIS_UIA_PID"], "42")
            self.assertNotIn("IRIS_SETTINGS", kwargs["env"])
            self.assertEqual(kwargs["env"].get("IRIS_UIA_M2"), "1" if m2 else None)
            self.assertLess(len(subprocess.list2cmdline(command).encode("utf-16-le")) // 2, 32767)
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
            extra = [root / "Iris 章节 #2.mka"] if m2 else []
            self.assertEqual(command, [self.binary, root / "Iris 红 蓝 #1.y4m", *extra])
            if m2:
                self.assertIn(b"A_PCM/INT/LIT", command[2].read_bytes())
            self.assertTrue(command[1].read_bytes().startswith(b"YUV4MPEG2 "))
            for key in ("HOME", "USERPROFILE", "TEMP", "APPDATA", "LOCALAPPDATA"):
                self.assertEqual(Path(kwargs["env"][key]), root)
            self.assertFalse(any(key.startswith("IRIS_") for key in kwargs["env"]))
            return player

        ambient = {"IRIS_UIA_M2": "1", "SYSTEMROOT": str(self.binary.parent), "IRIS_UIA_PID": "99", "IRIS_SETTINGS": "real"}
        with patch.dict(probe.os.environ, ambient), patch.object(probe.sys, "platform", "win32"), \
             patch.object(subprocess, "CREATE_NO_WINDOW", 0x08000000, create=True), \
             patch.object(subprocess, "Popen", side_effect=launch_player), \
             patch.object(subprocess, "run", side_effect=automate), \
             patch("builtins.print"):
            if m2:
                probe.run(self.binary, m2=True)
            else:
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

    def test_m2_runs_in_one_window_and_aborts_on_foreground_loss_or_incomplete_output(self):
        self.launch(m2=True, output=M2_OBSERVATIONS)
        self.player.kill.assert_not_called()
        self.assertFalse(self.root.exists())
        for bad in ({"error": "UIA foreground line 42 RuntimeException"}, {"timeout": True},
                    {"output": OBSERVATIONS}, {"leaked": True, "output": M2_OBSERVATIONS}):
            with self.subTest(bad=bad), self.assertRaises(RuntimeError):
                self.launch(m2=True, **bad)
            if "timeout" in bad or "error" in bad:
                self.player.kill.assert_called_once_with()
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
