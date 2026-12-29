"""Offline counterexamples for Iris Next's ordinary Windows animation probe."""
from pathlib import Path
import re
import struct
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch
import zlib

if __package__:
    from . import probe_animation_uia as probe
else:
    import probe_animation_uia as probe


NONCE = "ab438e09"


def transcript(pid=42, nonce=NONCE):
    # Oracle independent of the probe's validator and the on-screen samples.
    rows = []

    def picture(slot, name):
        rows.append(f"input-status ControlType.StatusBar {slot}/3  已选媒体  {name} observed")
        rows.append("photo-image ControlType.Image 图片，192 × 128 像素 observed")

    def trace(stage, offset=None):
        duration = 2500 if offset is None else 3400
        for ms in range(0, duration + 1, 100):
            if offset is None:
                color = "G" if stage == "paused" else "M"
            else:
                at = (ms + offset) % 2200
                color = "R" if at < 750 else ("G" if at < 1400 else "B")
            rows.append(f"sample {stage} {ms} {color}")
        rows.append("end " + stage)

    motion = f"motion-{nonce}.gif"
    pause = "photo-animation ControlType.Button 暂停动图 focus=True"
    picture(1, motion)
    rows.append(pause)
    trace("playing", 0)
    rows.append("photo-animation ControlType.Button 播放动图 focus=True")
    trace("paused")
    rows.append(pause)
    trace("resumed", 900)
    picture(2, f"still-{nonce}.png")
    rows.extend(["retired animation rejected", "retired picture rejected", "photo-in ControlType.Button 放大 focus=True"])
    trace("still")
    picture(3, motion)
    rows.extend([pause, "retired reopened rejected"])
    trace("reopened", 1700)
    rows.append("nodes removed")
    return "".join(f"{pid} {line}\n" for line in rows)


class AnimationUIA(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()

    def test_explicit_same_size_gif_png_gif_has_exact_color_planes_holds_and_infinite_loop(self):
        paths = probe.make_inputs(self.root, NONCE)
        self.assertEqual(paths, [Path(f"media/{name}-{NONCE}.{suffix}")
                                 for name, suffix in (("motion", "gif"), ("still", "png"), ("motion", "gif"))])
        self.assertEqual(set((self.root / "media").iterdir()), {self.root / path for path in paths})
        data = (self.root / paths[0]).read_bytes()
        self.assertEqual(data[:6], b"GIF89a")
        self.assertEqual(struct.unpack_from("<HH", data, 6), (192, 128))
        self.assertEqual(data[13:22], bytes.fromhex("ff0000 00ff00 0000ff"))
        repeat = b"\x21\xff\x0bNETSCAPE2.0\x03\x01\0\0\0"
        self.assertEqual(data[25:25 + len(repeat)], repeat)
        index = 25 + len(repeat)
        for color, hold in enumerate((75, 65, 80)):
            self.assertEqual(data[index:index + 8], b"\x21\xf9\x04\x00" + struct.pack("<H", hold) + b"\0\0")
            index += 8
            self.assertEqual(data[index:index + 11], b"," + struct.pack("<HHHHBB", 0, 0, 192, 128, 0, 2))
            index += 11
            payload = bytearray()
            while data[index]:
                n = data[index]
                payload.extend(data[index + 1:index + n + 1])
                index += n + 1
            index += 1
            # Each 6-bit pair must be CLEAR (4) followed by a literal
            # palette index. The stream ends with the 3-bit STOP code (5).
            self.assertEqual(len(payload), 192 * 128 * 6 // 8 + 1)
            self.assertEqual(payload[-1], 5)
            words = {int.from_bytes(payload[i:i + 3], "little") for i in range(0, len(payload) - 1, 3)}
            self.assertEqual(len(words), 1)
            word = words.pop()
            self.assertEqual([(word >> i) & 7 for i in range(0, 24, 3)], [4, color] * 4)
        self.assertEqual(data[index:], b";")
        still = (self.root / paths[1]).read_bytes()
        self.assertEqual(still[:8], b"\x89PNG\r\n\x1a\n")
        self.assertEqual(struct.unpack_from(">II", still, 16), (192, 128))
        self.assertNotIn(b"acTL", still)
        start = still.index(b"IDAT") + 4
        length = struct.unpack_from(">I", still, start - 8)[0]
        self.assertEqual(zlib.decompress(still[start:start + length]), (b"\0" + b"\xff\0\xff\xff" * 192) * 128)
        with self.assertRaises(FileExistsError):
            probe.make_inputs(self.root, NONCE)
        self.assertEqual((self.root / paths[0]).read_bytes(), data)

    def test_unexpected_fixture_or_identity_cannot_overwrite_or_escape(self):
        for name in ("", "aabbcc", "abcdefgh", "../abcde", "1234567\n"):
            with self.assertRaises(RuntimeError):
                probe.make_inputs(self.root, name)
        self.assertFalse(list(self.root.iterdir()))
        with patch.object(probe.fixtures, "HOLDS", (75, 65, 80)), self.assertRaises(RuntimeError):
            probe.make_inputs(self.root, NONCE)

    def test_roles_focus_order_same_occurrence_owner_and_cleanup_are_mandatory(self):
        body = transcript()
        probe.validate(42, NONCE, body)
        rows = body.splitlines()
        for i, row in enumerate(rows):
            if " sample " in row:
                continue
            for changed in ([], [row, row], ["43" + row[2:]]):
                with self.subTest(line=i), self.assertRaises(RuntimeError):
                    probe.validate(42, NONCE, "\n".join(rows[:i] + changed + rows[i + 1:]))
        for before, after in [
            ("ControlType.Image", "ControlType.Button"), ("ControlType.Button", "ControlType.Text"),
            ("192 × 128", "192 × 127"), ("播放动图", "暂停动图"), ("暂停动图", "播放"),
            ("focus=True", "focus=False"), ("2/3", "1/3"), ("3/3", "1/3"),
            ("已选媒体", "正在打开"), ("retired animation rejected", "retired animation accepted"),
            ("retired reopened rejected", "retired reopened accepted"), ("42 sample", "0 sample"),
            ("nodes removed", "nodes retained"), (NONCE, "00112233"),
        ]:
            with self.subTest(value=before), self.assertRaises(RuntimeError):
                probe.validate(42, NONCE, body.replace(before, after, 1))
        for pid, nonce in [(0, NONCE), (True, NONCE), (42, "bad-name")]:
            with self.assertRaises(RuntimeError):
                probe.validate(pid, nonce, body)

    def test_static_labels_cannot_substitute_for_ordered_timed_pixel_evidence(self):
        body = transcript()
        cases = {
            "still playing when paused": body.replace("paused 1700 G", "paused 1700 R"),
            "late GIF over still": body.replace("still 2400 M", "still 2400 B"),
            "first frame never moved": re.sub(r"(sample playing \d+) [RGB]", r"\1 R", body),
            "wrong cycle": re.sub(r"(sample reopened \d+) [RG]", r"\1 B", body),
            "missing resume": re.sub(r"(sample resumed \d+) [RGB]", r"\1 G", body),
            "blank client": body.replace("playing 400 R", "playing 400 ?"),
            "reversed time": body.replace("playing 500 R", "playing 300 R"),
            "missing hold": body.replace("42 sample paused 2500 G\n", ""),
            "blind interval": re.sub(r"42 sample still 1[2345]00 M\n", "", body),
            "replayed line": body.replace("42 sample paused 500 G\n", "42 sample paused 500 G\n" * 2),
            "forged timing": re.sub(r"(sample playing )(\d+) [RGB]",
                                    lambda m: f"{m[1]}{m[2]} {'RGB'[(int(m[2]) // 100) % 3]}", body),
            "no samples": re.sub(r"42 sample resumed .*\n", "", body),
            "extra output": body + "42 nodes removed\n",
        }
        for case, changed in cases.items():
            with self.subTest(case=case):
                self.assertNotEqual(body, changed)
                with self.assertRaises(RuntimeError):
                    probe.validate(42, NONCE, changed)

    def test_only_a_single_launch_bound_foreground_tree_and_client_are_observed(self):
        source = probe.helper()
        self.assertIn("GetProcessById([int]$env:IRIS_UIA_PID)", source)
        self.assertIn("$player.MainWindowHandle -ne $handle", source)
        self.assertIn("$node.Current.ProcessId -ne $player.Id", source)
        self.assertIn("Assert-IrisOwner $script:focused", source)
        self.assertIn("if (!$script:foreground -and $id -ne 'photo-animation')", source)
        self.assertIn("GetForegroundWindow() == hwnd", source)
        self.assertIn("Active(hwnd, pid) && PostMessageW(hwnd, 0x101", source)
        self.assertIn("if (Find-IrisNode 'photo-animation')", source)
        self.assertIn("Test-IrisRetired 'reopened' { $oldAction.Invoke() }", source)
        for reason in ("ratio", "foreground", "window-rect", "client-rect", "mapping",
                       "outside", "covered", "window-moved", "client-moved", "no-dc", "no-pixel"):
            self.assertIn(f'return "{reason}"', probe.PIXEL)
        self.assertIn("$script:stage = $script:stage + '-' + $result", source)
        self.assertIn("GetWindowThreadProcessId(hwnd, out owner)", source)
        self.assertIn("owner == pid && GetForegroundWindow() == hwnd", source)
        guard, sampling = probe.PIXEL.split("public static string PictureColor")
        for check in ("!Active(hwnd, pid)", "!current.Equals(outer)", "!current.Equals(client)",
                      "!mapped.Equals(local)", "mapped.X < current.Left", "mapped.Y < current.Top",
                      "mapped.X >= current.Right", "mapped.Y >= current.Bottom",
                      "WindowFromPoint(point) != hwnd", "Active(hwnd, pid) ? null"):
            self.assertIn(check, guard)
        self.assertEqual(source.count("GetDC("), 2)  # declaration + a single call
        self.assertEqual(source.count("GetPixel("), 2)
        self.assertEqual(source.count("ReleaseDC("), 2)
        self.assertIn("finally {\n        ReleaseDC(IntPtr.Zero, dc);", sampling)
        self.assertIn("if (WindowFromPoint(point) != hwnd)", sampling.split("GetDC(IntPtr.Zero)")[0])
        before, after = sampling.split("value = GetPixel(dc, point.X, point.Y);")
        for block in [before.split("GetDC(IntPtr.Zero);")[1], after.split("finally")[0]]:
            self.assertIn("reason = CheckPoint(hwnd, pid, outer, client, point, local);\n"
                          "        if (reason != null) return reason;", block)
        self.assertIn("if (value == 0xffffffff) return \"no-pixel\";", after)
        self.assertNotRegex(sampling, r"return\s+(?:value|r\b|g\b|b\b)|Console\.|WriteLine")
        self.assertLess(source.index("Get-Picture ('1/3"), source.index("Get-IrisFocus 'photo-animation'"))
        self.assertEqual(re.findall(r"(?m)^    Send-IrisKey (\d+)$", source), ["13", "34", "34"])
        self.assertEqual(source.count("Invoke-IrisButton $pause"), 1)
        self.assertNotRegex(source, r"(?i)RootElement|FocusedElement|GetDesktopWindow|SetForegroundWindow|"
                                    r"AttachThreadInput|SendInput|SendKeys|keybd_event|GetWindowDC|"
                                    r"GetDC\(0|CopyFromScreen|BitBlt|PrintWindow|GetDIBits|StretchBlt|"
                                    r"Clipboard|Start-Process|OpenFileDialog|SaveFileDialog|photo-delete|photo-copy")
        self.assertNotIn(probe.profile.PROFILE, source)
        with patch.object(probe.profile, "PROFILE", ""), self.assertRaises(RuntimeError):
            probe.helper()
        with patch.object(probe.profile.base, "UIA", source), self.assertRaises(RuntimeError):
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
            self.assertEqual(len(command), 5)
            self.assertEqual(command[2], command[4])
            self.assertEqual([p.suffix for p in command[2:]], [".gif", ".png", ".gif"])
            self.assertTrue(all(p.parent == Path("media") and (root / p).is_file() for p in command[2:]))
            self.assertFalse(any(key.startswith("IRIS_") for key in kwargs["env"]))
            self.nonce = command[2].stem.split("-")[1]
            return self.player

        def run(command, **kwargs):
            root = check(command, kwargs)
            self.assertEqual(command[0], self.root / "System32/WindowsPowerShell/v1.0/powershell.exe")
            self.assertEqual(command[1:-1], ["-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command"])
            self.assertEqual(command[-1], probe.helper())
            self.assertEqual(kwargs["env"]["IRIS_UIA_PID"], "385")
            self.assertEqual(kwargs["env"]["IRIS_UIA_M2"], "1")
            self.assertEqual(kwargs["env"]["IRIS_UIA_ANIMATION"], self.nonce)
            self.assertIn(kwargs["timeout"], range(1, 121))
            if fault == "timeout":
                raise subprocess.TimeoutExpired(command, kwargs["timeout"])
            if fault == "foreground":
                return subprocess.CompletedProcess(command, 1, stdout="sensitive-sample", stderr="sensitive-sample")
            if fault == "changed":
                (root / "media" / f"motion-{self.nonce}.gif").write_bytes(b"changed")
            if fault == "leaked":
                (root / "iris-next-dev-probe").mkdir()
            stdout = "sensitive-sample" if fault == "bad" else transcript(385, self.nonce)
            return subprocess.CompletedProcess(command, 0, stdout=stdout, stderr="")

        env = {"SYSTEMROOT": str(self.root), "IRIS_SETTINGS": "private", "IRIS_UIA_PID": "999"}
        with patch.dict(probe.os.environ, env), patch.object(probe.sys, "platform", "win32"), \
             patch.object(subprocess, "CREATE_NO_WINDOW", 0x08000000, create=True), \
             patch.object(subprocess, "Popen", side_effect=spawn), patch.object(subprocess, "run", side_effect=run), \
             patch("builtins.print"):
            probe.run(binary)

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

    def test_non_windows_never_launches_or_touches_inputs(self):
        with patch.object(probe.sys, "platform", "linux"), patch.object(subprocess, "Popen") as spawn:
            with self.assertRaisesRegex(RuntimeError, "visible Windows desktop"):
                probe.run(self.root / "missing.exe")
            spawn.assert_not_called()
            self.assertFalse(list(self.root.iterdir()))


if __name__ == "__main__":
    unittest.main()
