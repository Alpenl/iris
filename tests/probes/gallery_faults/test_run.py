"""Offline contract checks only. These fixtures never count as a GPUI run."""
import io
from contextlib import redirect_stderr
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import run


REPORT = b"""iris-gallery-faults: seed=49524953 target=Entity frames=5 live=1 released=0 named=1 stale=0 fresh=1
iris-gallery-faults: seed=49524953 target=Entity frames=5 live=0 released=1 named=1 stale=0 fresh=1
iris-gallery-faults: seed=49524953 target=Name frames=3 live=0 released=1 named=0 stale=0 fresh=1
iris-gallery-faults: seed=49524953 target=Name frames=3 live=0 released=1 named=1 stale=0 fresh=1
iris-gallery-faults: seed=49524953 target=Callback frames=4 live=0 released=1 named=1 stale=1 fresh=1
iris-gallery-faults: seed=49524953 target=Callback frames=4 live=0 released=1 named=1 stale=0 fresh=1
iris-gallery-faults: closed and released 6
"""


class ReportTests(unittest.TestCase):
    def reject(self, output=REPORT, status=0, diagnostics=b""):
        with self.assertRaises(run.TrialFailure):
            run.validate(status, output, diagnostics)

    def test_exact_pairs_and_final_release_are_mandatory(self):
        for output in (REPORT, REPORT.replace(b"\n", b"\r\n")):
            self.assertEqual(run.validate(0, output, b""), REPORT.decode().strip())
        rows = REPORT.splitlines(keepends=True)
        for i, row in enumerate(rows):
            self.reject(b"".join(rows[:i] + rows[i + 1:]))
            self.reject(b"".join(rows[:i] + [row] + rows[i:]))
        for i in (0, 2, 4):
            self.reject(REPORT.replace(rows[i], rows[i + 1]))
            self.reject(REPORT.replace(rows[i + 1], rows[i]))
            self.reject(REPORT.replace(rows[i] + rows[i + 1], rows[i + 1] + rows[i]))

    def test_wrong_observations_and_noop_callbacks_do_not_count(self):
        for field, wrong in (
            (b"49524953", b"49524954"), (b"frames=5", b"frames=3"),
            (b"live=1", b"live=0"), (b"released=1", b"released=0"),
            (b"named=0", b"named=1"), (b"stale=1", b"stale=0"),
            (b"fresh=1", b"fresh=0"), (b"released 6", b"released 5"),
        ):
            with self.subTest(field=field):
                self.reject(REPORT.replace(field, wrong, 1))

    def test_exit_zero_does_not_hide_errors_or_a_truncated_report(self):
        for output in (b"", REPORT[:-1], REPORT * 2, b"ignored\n" + REPORT, REPORT + b"x"):
            self.reject(output)
        self.reject(status=1)
        for error in (b"iris-gallery-faults failed", b"thread panicked at", b"fault trials incomplete"):
            self.reject(diagnostics=error)

    def test_unavailable_runtime_fails_without_dumping_child_logs(self):
        for error in (RuntimeError("private"), subprocess.TimeoutExpired("private", 70)):
            with patch.object(run, "run", side_effect=error), redirect_stderr(io.StringIO()) as log:
                self.assertEqual(run.main(["--bin", "ui_gallery", "--session", "linux-x11"]), 1)
                self.assertNotIn("private", log.getvalue())
        with patch.object(run.sys, "platform", "linux"), self.assertRaises(run.TrialFailure):
            run.run(Path("ui_gallery"), "windows")

    def test_windows_activation_timeout_reaps_only_the_launched_gallery(self):
        with tempfile.TemporaryDirectory() as temp, patch.object(run.subprocess, "Popen") as popen:
            root, binary = Path(temp), Path(temp, "ui_gallery.exe")
            child = popen.return_value
            child.pid = 73
            child.poll.return_value = None
            with patch.object(run, "_command", side_effect=RuntimeError("watchdog")) as helper:
                with self.assertRaisesRegex(RuntimeError, "watchdog"):
                    run.windows(binary, root, {"SYSTEMROOT": temp})
            self.assertEqual(popen.call_args.args[0], [binary, "--check-faults"])
            self.assertEqual(helper.call_args.args[2]["IRIS_UIA_PID"], "73")
            self.assertEqual(helper.call_args.args[2]["IRIS_GALLERY_EXE"], str(binary))
            self.assertEqual(helper.call_args.args[3], 70)
            child.kill.assert_called_once_with()
            child.wait.assert_called_once_with(timeout=5)


if __name__ == "__main__":
    unittest.main()
