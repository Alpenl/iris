"""Independent transcripts and counterexamples for the Windows slideshow probe."""
from pathlib import Path
import struct
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch
import zlib

if __package__:
    from . import probe_slideshow_uia as probe
else:
    import probe_slideshow_uia as probe


NONCE = "e1a2f9c8"


def transcript(pid=42, nonce=NONCE):
    rows = []

    def button(name, label):
        rows.append(f"{name} ControlType.Button {label} focus=True")

    def status(name, label):
        rows.append(f"{name} ControlType.StatusBar {label} observed")

    def position(n, paused=False):
        status("slides-status", f"{n}/3 · 轮播" + ("已暂停" if paused else ""))

    def photo(slot, color):
        status("input-status", f"{slot}/5  已选媒体  {color}-{nonce}.png")
        rows.extend(["photo-image ControlType.Image 图片，192 × 128 像素 observed",
                     "visible " + color])

    def interval(seconds):
        button("slides-interval", f"更改每张照片的停留秒数 · {seconds}")

    def samples(stage, color, end, start=0):
        for ms in range(start, end + 1, 100):
            rows.append(f"sample {stage} {ms} {color}")
        rows.append("end " + stage)

    button("tools", "展开右栏")
    photo(1, "R")
    rows.append("tools ControlType.Button 展开右栏 state=Collapsed")
    button("gallery-more", "列表选项")
    rows.append("tools ControlType.Button 收起右栏 state=Expanded")
    button("gallery-rows", "列表")
    button("gallery-more", "列表选项")
    interval(5)
    button("slides-mark", "将选中照片设为轮播起点")
    status("slides-range", "轮播起点 1 …")
    rows.append("slides-start ControlType.Button 按队列顺序轮播照片 unavailable")
    rows.append(f"gallery-option-4 ControlType.ListItem 图片，B-{nonce}.png，缩略图已就绪 selected")
    status("input-status", f"1/5  已选媒体  R-{nonce}.png")
    button("slides-mark", "将选中照片设为终点，重复选择起点可取消")
    status("slides-range", "轮播选区 1–4")
    button("slides-start", "按队列顺序轮播照片")
    position(1)
    button("tools", "收起右栏")
    rows.append("tools ControlType.Button 展开右栏 state=Collapsed")
    rows.append("retired setup rejected")
    photo(1, "R")
    button("slides-pause", "暂停轮播")
    samples("first", "R", 4300, 600)
    rows.append("change first 4990 5090")
    position(2)
    photo(3, "G")
    rows.append("retired red rejected")
    button("slides-pause", "暂停轮播")
    button("slides-pause", "继续轮播")
    position(2, True)
    samples("paused", "G", 5500)
    for seconds in (5, 10, 30, 3):
        interval(seconds)
    button("slides-pause", "继续轮播")
    position(2, True)
    samples("adjusted", "G", 3500)
    button("slides-pause", "暂停轮播")
    position(2)
    samples("resumed", "G", 2400, 200)
    rows.append("change resumed 2980 3070")
    position(3)
    photo(4, "B")
    rows.append("retired green rejected")
    button("slides-previous", "轮播上一张")
    button("slides-next", "轮播下一张")
    samples("before", "B", 1100)
    position(1)
    photo(1, "R")
    rows.append("retired blue rejected")
    button("slides-next", "轮播下一张")
    samples("manual", "R", 2400, 400)
    rows.append("change manual 2970 3050")
    position(2)
    photo(3, "G")
    rows.append("retired wrap rejected")
    button("slides-next", "轮播下一张")
    button("slides-stop", "结束轮播")
    rows.extend(["retired stop rejected", "retired pause rejected", "retired next rejected",
                 "retired previous rejected", "retired interval rejected", "retired status rejected"])
    photo(3, "G")
    button("photo-in", "放大")
    samples("stopped", "G", 3500)
    photo(4, "B")
    button("photo-in", "放大")
    photo(5, "M")
    button("photo-in", "放大")
    rows.append("nodes removed")
    return "".join(f"{pid} {row}\n" for row in rows)


class SlideshowUIA(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()

    def test_provenance_full_png_planes_and_the_omitted_video(self):
        paths = probe.make_inputs(self.root, NONCE)
        self.assertEqual(paths, [Path("media") / f"{name}-{NONCE}.{suffix}" for name, suffix in
                                 (("R", "png"), ("clip", "y4m"), ("G", "png"), ("B", "png"), ("M", "png"))])
        self.assertEqual(set((self.root / "media").iterdir()), {self.root / path for path in paths})
        colors = {"R": b"\xff\0\0", "G": b"\0\xff\0", "B": b"\0\0\xff", "M": b"\xff\0\xff"}
        for path in paths:
            data = (self.root / path).read_bytes()
            if path.suffix == ".y4m":
                self.assertTrue(data.startswith(b"YUV4MPEG2 W96 H64 F10:1 "))
                self.assertEqual(data.count(b"FRAME\n"), 100)
                continue
            self.assertEqual(data[:8], b"\x89PNG\r\n\x1a\n")
            at = 8
            chunks = []
            while at < len(data):
                length = int.from_bytes(data[at:at + 4], "big")
                name = data[at + 4:at + 8]
                body = data[at + 8:at + 8 + length]
                crc = data[at + 8 + length:at + 12 + length]
                self.assertEqual(int.from_bytes(crc, "big"), zlib.crc32(name + body))
                at += 12 + length
                chunks.append((name, body))
            self.assertEqual(at, len(data))
            self.assertEqual([key for key, _ in chunks], [b"IHDR", b"IDAT", b"IEND"])
            self.assertEqual(chunks[0][1], struct.pack(">2I5B", 192, 128, 8, 2, 0, 0, 0))
            self.assertEqual(zlib.decompress(chunks[1][1]), (b"\0" + colors[path.name[0]] * 192) * 128)
        with self.assertRaises(FileExistsError):
            probe.make_inputs(self.root, NONCE)

    def test_no_untrusted_path_or_unbound_identity(self):
        for value in ("", "ab", "../ace99", "AB123456", "aaaaaaaa\n"):
            with self.assertRaises(RuntimeError):
                probe.make_inputs(self.root, value)
            with self.assertRaises(RuntimeError):
                probe.validate(42, value, transcript())
        self.assertFalse(list(self.root.iterdir()))
        for pid in (False, True, 0, -1, 3.2, "42"):
            with self.assertRaises(RuntimeError):
                probe.validate(pid, NONCE, transcript())

    def test_every_control_label_owner_observation_and_retirement_is_mandatory(self):
        good = transcript()
        probe.validate(42, NONCE, good)
        rows = good.splitlines()
        for i, row in enumerate(rows):
            if " sample " in row:
                continue
            for changed in ([], [row, row], ["49" + row[2:]]):
                with self.subTest(i=i), self.assertRaises(RuntimeError):
                    probe.validate(42, NONCE, "\n".join(rows[:i] + changed + rows[i + 1:]))
        for before, after in [
            ("1–4", "1–5"), ("ControlType.ListItem", "ControlType.Button"),
            ("selected", "unselected"), ("focus=True", "focus=False"), ("unavailable", "enabled"),
            ("ControlType.StatusBar", "ControlType.Text"), ("192 × 128", "128 × 192"),
            ("已选媒体", "正在打开"), ("3/5", "2/5"), ("4/5", "5/5"), ("3/3", "3/4"),
            ("轮播已暂停", "轮播"), ("暂停轮播", "继续轮播"), ("秒数 · 10", "秒数 · 30"),
            ("retired next rejected", "retired next accepted"), (NONCE, "ffedcba0"),
            ("visible B", "visible G"), ("visible M", "visible R"),
        ]:
            self.assertIn(before, good)
            with self.subTest(before=before), self.assertRaises(RuntimeError):
                probe.validate(42, NONCE, good.replace(before, after, 1))
        with self.assertRaises(RuntimeError):
            probe.validate(42, NONCE, good + "42 extra\n")

    def test_no_early_advance_stale_timer_synthetic_jump_or_gap(self):
        good = transcript()
        for phase, old, expected in [("first", "4990 5090", 5000),
                                     ("resumed", "2980 3070", 3000), ("manual", "2970 3050", 3000)]:
            for bad in [f"{expected - 50} {expected - 1}", "0 3100", "3000 3000", "4900 7000",
                        f"{expected} {expected - 1}", "7010 7070"]:
                with self.subTest(phase=phase, bad=bad), self.assertRaises(RuntimeError):
                    probe.validate(42, NONCE, good.replace(f"change {phase} {old}", f"change {phase} {bad}"))
        for phase, color in (("first", "R"), ("paused", "G"), ("adjusted", "G"), ("resumed", "G"),
                             ("before", "B"), ("manual", "R"), ("stopped", "G")):
            row = f"42 sample {phase} 900 {color}"
            self.assertIn(row, good)
            for changed in (row + "\n" + row, f"42 sample {phase} 900 ?", row[:-1] + "M", "8" + row[1:]):
                with self.subTest(phase=phase), self.assertRaises(RuntimeError):
                    probe.validate(42, NONCE, good.replace(row, changed))
            for skip in (range(0, 2200), range(700, 1100), range(1000, 5600)):
                truncated = [line for line in good.splitlines()
                             if not (line.startswith("42 sample " + phase + " ") and int(line.split()[3]) in skip)]
                with self.subTest(phase=phase), self.assertRaises(RuntimeError):
                    probe.validate(42, NONCE, "\n".join(truncated))

    def test_window_and_single_point_are_exactly_the_reviewed_host(self):
        trusted = probe.animation.helper()
        source = probe.helper()
        first = "if (!$script:foreground -and $id -ne 'photo-animation')"
        prefix = "    if ($script:segment) { $stage = $script:segment + '-' + $stage }\n"
        self.assertEqual(source.count(prefix), 1)
        self.assertEqual(source.replace(prefix, ""), trusted.replace(first, "if (!$script:foreground -and $id -ne 'tools')")
                         .replace(probe.animation.ANIMATION, probe.SLIDESHOW))
        self.assertEqual(source.count(probe.animation.PIXEL), 1)
        self.assertNotIn(probe.animation.ANIMATION, source)
        self.assertEqual(source.count("GetPixel("), 2)
        self.assertEqual(source.count("GetDC("), 2)
        self.assertEqual(source.count("::PictureColor("), 1)
        self.assertIn("GetForegroundWindow() == hwnd", source)
        self.assertIn("GetWindowThreadProcessId(hwnd, out owner)", source)
        self.assertIn("WindowFromPoint(point) != hwnd", source)
        self.assertIn("Assert-IrisOwner $image", probe.SLIDESHOW)
        self.assertIn("$info.AutomationId -cne 'photo-image'", probe.SLIDESHOW)
        self.assertIn("if (!$script:foreground -or $info.ControlType -ne $types::Image", probe.SLIDESHOW)
        self.assertIn("if ($at - $last -gt 350)", probe.SLIDESHOW)
        self.assertIn("if (!$script:focused.Current.HasKeyboardFocus", probe.SLIDESHOW)
        self.assertIn("$player.MainWindowHandle -ne $handle", source)
        self.assertIn("Assert-IrisOwner $script:focused", source)
        self.assertLess(source.index("$item.Current.Name -ceq $red"), source.index("$trigger = Get-IrisFocus"))
        self.assertEqual([line.strip() for line in probe.SLIDESHOW.splitlines()
                          if line.strip().startswith("Send-IrisKey")],
                         ["Send-IrisKey 13", "Send-IrisKey 13", "Send-IrisKey 34", "Send-IrisKey 34"])
        self.assertIn("$clock = [Diagnostics.Stopwatch]::StartNew()\n    Invoke-SlideButton 'slides-next' $next", source)
        self.assertIn("Test-IrisRetired 'next' { $oldNext.Invoke() }", source)
        self.assertIn("Test-IrisRetired 'previous' { $oldPrevious.Invoke() }", source)
        self.assertIn("Test-IrisRetired 'stop' { $oldStop.Invoke() }", source)
        self.assertIn("if ($sample -cne $script:confirmed)", source)
        self.assertIn("Test-IrisRetired 'status' { $null = $oldStatus.GetCurrentPropertyValue", source)
        for key in ("input-play", "photo-animation", "transport", "position"):
            self.assertIn(f"Find-IrisNode '{key}'", probe.SLIDESHOW)
        self.assertNotRegex(source, r"(?i)RootElement|FocusedElement|GetDesktopWindow|SetForegroundWindow|"
                                    r"AttachThreadInput|SendInput|SendKeys|keybd_event|GetWindowDC|"
                                    r"CopyFromScreen|BitBlt|PrintWindow|GetDIBits|StretchBlt|Clipboard|"
                                    r"Start-Process|OpenFileDialog|SaveFileDialog|photo-delete|photo-copy")
        self.assertNotRegex(probe.SLIDESHOW, r"(?i)DllImport|PostMessage|PostKey|FromHandle|GetDC|GetPixel|"
                                              r"SetFocus\(|\[IO\.|Invoke-Expression")
        for bad in (trusted + first, trusted.replace(probe.animation.PIXEL, ""),
                    trusted.replace(probe.animation.ANIMATION, ""), trusted + probe.animation.ANIMATION):
            with patch.object(probe.animation, "helper", return_value=bad), self.assertRaises(RuntimeError):
                probe.helper()

    def test_gallery_requires_disclosure_and_action_failures_are_identifiable(self):
        source = probe.SLIDESHOW
        self.assertIn("[System.Windows.Automation.ExpandCollapsePattern]::Pattern", source)
        self.assertEqual(source.count("Get-SlidePattern 'tools' $trigger $expand"), 2)
        self.assertEqual(source.count("$disclosure.Collapse()"), 1)
        self.assertIn("Assert-IrisOwner $trigger\n    $disclosure.Expand()", source)
        self.assertEqual(source.count("$disclosure.Expand()"), 1)
        self.assertEqual(source.count("$disclosure.Current.ExpandCollapseState.ToString()"), 3)
        self.assertNotIn("Invoke-IrisButton", source)
        self.assertNotIn("Invoke-SlideButton 'tools' ", source)
        self.assertIn("$script:stage = $id + '-pattern'", source)
        self.assertIn("$script:stage = $id + '-invoke'", source)
        self.assertIn("$info.AutomationId -cne $id", source)
        self.assertIn("$script:stage = 'gallery-expand'", source)
        self.assertIn("$script:stage = 'gallery-option-4-select'", source)
        self.assertNotIn(".Exception.Message", probe.helper())
        with self.assertRaises(RuntimeError):
            probe.validate(42, NONCE, transcript().replace("state=Expanded", "state=Collapsed"))
        with patch.object(probe.animation, "helper", return_value=probe.animation.helper().replace(
                "[Console]::Error.WriteLine", "Write-Error")), self.assertRaises(RuntimeError):
            probe.helper()

    def exercise(self, fault=None):
        binary = self.root / "iris.exe"
        binary.touch()
        self.player = MagicMock(pid=385)
        self.player.poll.return_value = None if fault in ("timeout", "foreground", "hung") else 0
        self.player.wait.return_value = 1 if fault == "unclean" else 0
        if fault == "hung":
            self.player.wait.side_effect = [subprocess.TimeoutExpired("Iris", 3), 0]

        def check(command, kwargs):
            self.temp = root = kwargs["cwd"]
            env = kwargs["env"]
            for key in ("TEMP", "TMP", "TMPDIR", "HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA"):
                self.assertEqual(Path(env[key]), root)
            self.assertNotIn("IRIS_SETTINGS", env)
            self.assertEqual(kwargs["stdin"], subprocess.DEVNULL)
            self.assertLess(len(subprocess.list2cmdline(command).encode("utf-16-le")) // 2, 32767)
            return root

        def spawn(command, **kwargs):
            root = check(command, kwargs)
            self.assertEqual(command[:2], [binary, "--"])
            self.assertEqual(len(command), 7)
            self.assertEqual([p.suffix for p in command[2:]], [".png", ".y4m", ".png", ".png", ".png"])
            self.assertEqual([p.stem.split("-")[0] for p in command[2:]], ["R", "clip", "G", "B", "M"])
            self.assertTrue(all(p.parent == Path("media") and (root / p).is_file() for p in command[2:]))
            self.assertFalse(any(key.startswith("IRIS_") for key in kwargs["env"]))
            self.nonce = command[2].stem.split("-")[1]
            return self.player

        def run(command, **kwargs):
            root = check(command, kwargs)
            if command == [binary, "--probe-video"]:
                self.assertFalse(any(key.startswith("IRIS_") for key in kwargs["env"]))
                if fault == "devtools":
                    return subprocess.CompletedProcess(
                        command, 1, stdout=b"", stderr=b"iris-next-dev: the video probe requires its synthetic clip\n"
                    )
                return subprocess.CompletedProcess(command, 1, stdout=b"", stderr=b"usage: iris [options]\n")
            self.assertEqual(command[0], self.root / "System32/WindowsPowerShell/v1.0/powershell.exe")
            self.assertEqual(command[1:-1], ["-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command"])
            self.assertEqual(command[-1], probe.helper())
            self.assertEqual(kwargs["env"]["IRIS_UIA_PID"], "385")
            self.assertEqual(kwargs["env"]["IRIS_UIA_M2"], "1")
            self.assertEqual(kwargs["env"]["IRIS_UIA_SLIDES"], self.nonce)
            self.assertIn(kwargs["timeout"], range(1, 121))
            if fault == "timeout":
                raise subprocess.TimeoutExpired(command, kwargs["timeout"])
            if fault == "foreground":
                return subprocess.CompletedProcess(command, 1, stdout="sensitive-sample", stderr="sensitive-sample")
            if fault == "diagnostic":
                return subprocess.CompletedProcess(command, 1, stdout="sensitive-sample",
                                                   stderr="UIA setup-gallery-pattern line 251 InvalidOperationException\n")
            if fault == "changed":
                (root / "media" / f"G-{self.nonce}.png").write_bytes(b"changed")
            if fault == "leaked":
                (root / "iris-next-dev-probe").mkdir()
            stdout = "sensitive-sample" if fault == "bad" else transcript(385, self.nonce)
            return subprocess.CompletedProcess(command, 0, stdout=stdout, stderr="")

        env = {"SYSTEMROOT": str(self.root), "IRIS_SETTINGS": "private", "IRIS_UIA_PID": "999"}
        with patch.dict(probe.os.environ, env), patch.object(probe.sys, "platform", "win32"), \
             patch.object(subprocess, "CREATE_NO_WINDOW", 0x08000000, create=True), \
             patch.object(subprocess, "Popen", side_effect=spawn) as popen, \
             patch.object(subprocess, "run", side_effect=run), \
             patch("builtins.print"):
            self.popen = popen
            probe.run(binary)

    def test_devtools_binary_is_rejected_before_launching_slideshow(self):
        with self.assertRaisesRegex(RuntimeError, "ordinary build without devtools"):
            self.exercise("devtools")
        self.popen.assert_not_called()
        self.assertFalse(self.temp.exists())

    def test_disposable_inputs_process_watchdog_and_clean_exit(self):
        self.exercise()
        self.assertFalse(self.temp.exists())
        self.player.wait.assert_called_once_with(timeout=3)
        self.player.kill.assert_not_called()

    def test_failures_never_leak_raw_provider_output_and_only_cancel_the_child(self):
        for fault in ("timeout", "foreground", "hung", "unclean", "bad", "changed", "leaked"):
            with self.subTest(fault=fault), self.assertRaises(RuntimeError) as error:
                self.exercise(fault)
            self.assertNotIn("sensitive-sample", str(error.exception))
            self.assertFalse(self.temp.exists())
            if fault in ("timeout", "foreground", "hung"):
                self.player.kill.assert_called_once_with()
            else:
                self.player.kill.assert_not_called()

    def test_sanitized_probe_stage_is_kept_for_real_window_diagnosis(self):
        with self.assertRaisesRegex(RuntimeError, "^UIA setup-gallery-pattern line 251 InvalidOperationException$"):
            self.exercise("diagnostic")
        self.assertFalse(self.temp.exists())

    def test_non_windows_never_launches_or_touches_inputs(self):
        with patch.object(probe.sys, "platform", "linux"), patch.object(subprocess, "Popen") as spawn:
            with self.assertRaisesRegex(RuntimeError, "visible Windows desktop"):
                probe.run(self.root / "missing.exe")
            spawn.assert_not_called()
            self.assertFalse(list(self.root.iterdir()))


if __name__ == "__main__":
    unittest.main()
