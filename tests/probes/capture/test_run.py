"""Counterexamples for export checks. No player, desktop or clipboard."""

from contextlib import redirect_stdout
import io
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import run


RED = bytes((255, 0, 0, 255))
GREEN = bytes((0, 255, 0, 255))
YELLOW = bytes((255, 255, 0, 255))
PRIMARY = bytes((255, 255, 255, 255))
SECONDARY = bytes((255, 227, 183, 255))
BANDS = RED * 26 + GREEN * 100 + RED * 110 + YELLOW * 100 + RED * 24
BARE = b"".join(BANDS[n:n + 4] * 640 for n in range(0, len(BANDS), 4))


def captioned(primary=PRIMARY, secondary=SECONDARY, shade=64):
    output = bytearray(BARE)
    for text, y in ((primary, 340), (secondary, 19)):
        i = (640 * y + 310) * 4
        output[i:i + 80] = text * 8 + bytes((shade, 0, 0, 255)) * 12
    return bytes(output)


class CaptureChecks(unittest.TestCase):
    def test_plate_rejects_swapped_channels_and_upside_down_rows(self):
        run.plate(BARE)
        for pixels in (BARE.replace(RED, bytes((0, 0, 255, 255))),
                       BARE.replace(GREEN, YELLOW), RED * (640 * 360)):
            with self.assertRaises(RuntimeError):
                run.plate(pixels)

    def test_require_two_independent_caption_bands_and_opaque_background_mix(self):
        run.captions(BARE, captioned())
        for bad in (BARE, captioned(RED), captioned(secondary=RED),
                    captioned(SECONDARY, PRIMARY), captioned(shade=0),
                    PRIMARY + captioned()[4:]):
            with self.assertRaises(RuntimeError):
                run.captions(BARE, bad)

    def test_crop_in_display_coordinates_including_quarter_turn(self):
        self.assertEqual(run.crop_size(640, 360, (960, 480)), (640, 320))
        self.assertEqual(run.crop_size(360, 640, (960, 480)), (360, 180))
        centered = BARE[640 * 20 * 4:-640 * 20 * 4]
        run.compare_crop(BARE, centered, (640, 320), False)
        with self.assertRaises(RuntimeError):
            run.compare_crop(BARE, BARE[:len(centered)], (640, 320), False)
        row = b"".join(BANDS[i:i + 4] for i in range(359 * 4, -1, -4))
        run.compare_crop(BARE, row * 180, (360, 180), True)
        with self.assertRaises(RuntimeError):
            run.compare_crop(BARE, BANDS * 180, (360, 180), True)

    def test_decoder_rejects_nonopaque_or_transposed_output(self):
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        file = directory / "Iris-frame.png"
        file.write_bytes(b"\x89PNG\r\n\x1a\n" + bytes(16) + b"\x08\x06")
        header = b"P7\nWIDTH 2\nHEIGHT 1\nDEPTH 4\nENDHDR\n"
        with patch.object(run.subprocess, "run") as decoder:
            decoder.return_value.stdout = header + RED * 2
            self.assertEqual(run.decode(file, 2, 1), RED * 2)
            with self.assertRaises(RuntimeError):
                run.decode(file, 1, 2)
            for bad in (RED * 2 + RED, RED, RED + bytes(4)):
                decoder.return_value.stdout = header + bad
                with self.assertRaises(RuntimeError):
                    run.decode(file, 2, 1)

    def test_cancelled_or_unpublished_file_forbids_success(self):
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        for group in ("bare", "both", "crop", "turned", "cancelled"):
            (directory / group).mkdir()
            if group != "cancelled":
                (directory / group / "Iris-frame.png").touch()
        (directory / "bare/Iris-frame.jpg").touch()
        for name in ("cancelled/Iris-frame.png", "bare/.iris-part", "unexpected"):
            path = directory / name
            path.touch()
            with self.assertRaisesRegex(RuntimeError, "unexpected|residue"):
                run.verify_exports(directory, (960, 480))
            path.unlink()

    def test_driver_requires_devtools_before_opening_a_window(self):
        with (patch.object(run.sys, "platform", "darwin"),
              patch.object(run, "make_clip", lambda clip: clip.write_bytes(b"fixture")),
              patch.object(run.subprocess, "run") as process):
            process.return_value = subprocess.CompletedProcess([], 0, b"ordinary startup", b"")
            with self.assertRaisesRegex(RuntimeError, "devtools"):
                run.run(Path(__file__), "macos", "software", False)
            self.assertEqual(process.call_count, 1)
            self.assertEqual(process.call_args.args[0][1:], ["--check-startup", "--private-window"])

    def test_normal_capture_is_bound_to_private_temp_storage_and_unchanged_source(self):
        def process(command, *, cwd, env, **options):
            self.assertEqual(env["IRIS_PROBE_OUTPUT"], "capture-software")
            self.assertTrue(cwd.name.startswith("iris-capture-"))
            for key in ("HOME", "TMPDIR", "XDG_CONFIG_HOME", "XDG_CACHE_HOME"):
                self.assertEqual(Path(env[key]), cwd)
            self.assertNotIn("IRIS_SETTINGS", env)
            if command[1] == "--check-startup":
                output = b"iris-next-dev: startup ok, private window, idle, closed"
            else:
                self.assertEqual(command[1:], ["--", cwd / "capture.mp4"])
                output = (b"iris-probe: backend macos native\n"
                          b"iris-probe: capture software 960 480\n"
                          b"iris-probe: capture cancelled and conflict refused\n")
                if damage:
                    (cwd / "capture.mp4").write_bytes(b"replaced")
            return subprocess.CompletedProcess(command, 0, output, b"")

        with (patch.object(run.sys, "platform", "darwin"),
              patch.object(run, "make_clip", lambda clip: clip.write_bytes(b"fixture")),
              patch.object(run.subprocess, "run", process),
              patch.object(run, "verify_exports") as files, redirect_stdout(io.StringIO())):
            damage = False
            run.run(Path(__file__), "macos", "software", False)
            files.assert_called_once()
            self.assertFalse(files.call_args.args[0].parent.exists())
            damage = True
            with self.assertRaisesRegex(RuntimeError, "source changed"):
                run.run(Path(__file__), "macos", "software", False)
            files.assert_called_once()

    def test_strict_window_evidence(self):
        rows = [b"backend macos native", b"capture iosurface 960 491.5",
                b"capture cancelled and conflict refused"]

        def check(lines, code=0, error=b""):
            data = b"".join(b"iris-probe: " + row + b"\n" for row in lines)
            return run.validate(subprocess.CompletedProcess([], code, data, error), "macos", "iosurface")

        self.assertEqual(check(rows), (960, 491.5))
        for i, row in enumerate(rows):
            for replacement in ([], [row, row]):
                with self.assertRaises(RuntimeError):
                    check(rows[:i] + replacement + rows[i + 1:])
        for receipt in (b"capture software 960 480", b"capture iosurface 0 480",
                        b"capture iosurface 960 480 path", b"capture iosurface nan 480"):
            with self.assertRaises(RuntimeError):
                check([rows[0], receipt, rows[2]])
        for code, error in ((1, b""), (0, b"iris-probe failed: code"), (0, b"iris-next-dev: error")):
            with self.assertRaises(RuntimeError):
                check(rows, code, error)


if __name__ == "__main__":
    unittest.main()
