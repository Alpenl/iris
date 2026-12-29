"""Exercise the Gallery exit contract without launching a window."""
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import probe_ui_gallery as probe
else:
    import probe_ui_gallery as probe


BASIC = b"iris-ui-gallery: checked keyboard geometry closed\n"
STRICT = b"iris-ui-gallery: checked keyboard geometry accessibility closed\n"


class GalleryExitTests(unittest.TestCase):
    def test_appkit_exit_zero_does_not_mean_the_tree_was_ready(self):
        original = b"Gallery step 0 failed: window or accessibility not ready\n"
        for output in (b"", STRICT):
            with self.assertRaisesRegex(RuntimeError, "step 0"):
                probe.validate(0, output, original, a11y=True)
        with self.assertRaisesRegex(RuntimeError, "step 15"):
            probe.validate(0, STRICT, b"iris-ui-gallery failed: step 15: incorrect focus order\n", a11y=True)

    def test_only_bounded_geometry_survives_real_layout_failures(self):
        error = b"iris-ui-gallery failed: step 0: focused row is clipped or too small\n"
        geometry = (b"iris-ui-gallery layout: viewport=824.0,650.0 panel=132.0,126.0,560.0,368.0 "
                    b"row=133.0,127.0,558.0,31.0 offset=-0.5 expected=28.0")
        for extra in (b"", b" private"):
            with self.assertRaises(probe.GalleryFailure) as failure:
                probe.validate(0, BASIC, b"private log\n" + geometry + extra + b"\n" + error, a11y=False)
            message = str(failure.exception)
            self.assertIn("step 0", message)
            self.assertNotIn("private", message)
            self.assertEqual("row=133.0,127.0,558.0,31.0" in message, not extra)
            self.assertEqual("expected=28.0" in message, not extra)

    def test_mode_and_closed_window_are_required(self):
        for a11y, expected, other in [(False, BASIC, STRICT), (True, STRICT, BASIC)]:
            probe.validate(0, expected, b"", a11y=a11y)
            probe.validate(0, expected.replace(b"\n", b"\r\n"), b"system startup log", a11y=a11y)
            for bad in (b"", other, expected[:-1], expected.replace(b" closed", b""),
                        expected * 2, expected + other, b"prefix" + expected, expected + b"late failure",
                        expected + b"iris-ui-gallery failed: step 0\n"):
                with self.subTest(a11y=a11y, bad=bad), self.assertRaises(RuntimeError):
                    probe.validate(0, bad, b"", a11y=a11y)

    def test_marker_never_overrides_failure_or_diagnostic_channel(self):
        for code, stderr in [(1, b""), (-9, b""), (0, STRICT), (0, b"iris-ui-gallery failed: no window"),
                             (0, b"Error: \"UI Gallery did not finish\"")]:
            with self.subTest(code=code, stderr=stderr), self.assertRaises(RuntimeError):
                probe.validate(code, STRICT, stderr, a11y=True)

    @patch.object(probe.subprocess, "run")
    def test_rejects_an_unselected_or_ambiguous_mode_before_launch(self, run):
        for flags in ([], ["--check", "--check-a11y"], ["--check-a"]):
            with self.subTest(flags=flags), redirect_stderr(StringIO()), self.assertRaises(SystemExit) as exit_code:
                probe.main(["--bin", "ui_gallery", *flags])
            self.assertNotEqual(exit_code.exception.code, 0)
        run.assert_not_called()

    @patch.object(probe.sys, "platform", "linux")
    @patch.object(probe.os, "environ", {})
    @patch.object(probe.subprocess, "run")
    def test_missing_display_never_falls_back_to_a_headless_success(self, run):
        with redirect_stderr(StringIO()) as err:
            self.assertEqual(probe.main(["--bin", "ui_gallery", "--check-a11y"]), 1)
        self.assertIn("display", err.getvalue())
        run.assert_not_called()

    @patch.object(probe.sys, "platform", "darwin")
    @patch.object(probe.subprocess, "run")
    def test_invokes_only_the_requested_mode_in_a_private_home(self, run):
        for flag, payload in [("--check", BASIC), ("--check-a11y", STRICT)]:
            run.return_value = subprocess.CompletedProcess([], 0, payload, b"")
            with tempfile.TemporaryDirectory() as temp, redirect_stdout(StringIO()) as output:
                binary = Path(temp, "ui_gallery")
                binary.touch()
                self.assertEqual(probe.main(["--bin", str(binary), flag]), 0)
                self.assertEqual(output.getvalue().encode(), payload)
                self.assertEqual(run.call_args.args[0], [binary.resolve(), flag])
                kwargs = run.call_args.kwargs
                self.assertEqual(Path(kwargs["env"]["HOME"]), kwargs["cwd"])
                self.assertFalse(kwargs["cwd"].exists())
                self.assertEqual(kwargs["stdin"], subprocess.DEVNULL)
                self.assertTrue(kwargs["capture_output"])
                self.assertGreater(kwargs["timeout"], 15)
                self.assertFalse(kwargs.get("shell"))

    @patch.object(probe.sys, "platform", "darwin")
    @patch.object(probe.subprocess, "run")
    def test_cli_fails_without_publishing_window_logs_or_paths(self, run):
        with tempfile.TemporaryDirectory() as temp:
            binary = Path(temp, "ui_gallery")
            binary.touch()
            run.side_effect = [
                subprocess.CompletedProcess([], 0, b"", b"private text"),
                subprocess.TimeoutExpired([str(binary)], 25, output=STRICT),
                OSError("private text"),
                RuntimeError("private text"),
            ]
            for _ in range(4):
                with redirect_stderr(StringIO()) as err, redirect_stdout(StringIO()) as out:
                    self.assertEqual(probe.main(["--bin", str(binary), "--check-a11y"]), 1)
                    self.assertEqual(out.getvalue(), "")
                    self.assertNotIn(temp, err.getvalue())
                    self.assertNotIn("private text", err.getvalue())


if __name__ == "__main__":
    unittest.main()
