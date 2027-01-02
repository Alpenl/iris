"""Offline contract checks only. These fixtures never count as a GPUI run."""
import io
from contextlib import redirect_stderr
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch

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
    def setUp(self):
        self.enterContext(patch.object(run, "power_context", return_value="power=unknown"))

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

    def test_missing_example_precedes_launch_and_never_exposes_paths(self):
        with tempfile.TemporaryDirectory() as temp, patch.object(run.sys, "platform", "win32"):
            bad = Path(temp, "private", "ui_gallery.exe")
            example = bad.parent / "examples" / bad.name
            example.parent.mkdir(parents=True)
            example.touch()
            with patch.object(run.subprocess, "Popen") as launch, redirect_stderr(io.StringIO()) as log:
                self.assertEqual(run.main(["--bin", str(bad), "--session", "windows"]), 1)
            self.assertIn("binary lookup", log.getvalue())
            self.assertIn("examples/ui_gallery.exe", log.getvalue())
            self.assertNotIn("private", log.getvalue())
            launch.assert_not_called()

    def windows_failure(self, status, helper_error, *, output=b"", diagnostics=b""):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            binary = root / "examples" / "ui_gallery.exe"
            binary.parent.mkdir()
            (root / "mpv-2.dll").touch()
            child = Mock(pid=31)
            child.poll.return_value = status
            child.wait.return_value = status

            def launch(command, **kwargs):
                self.assertEqual(command, [binary, "--check-faults"])
                self.assertEqual(kwargs["stdin"], subprocess.DEVNULL)
                kwargs["stdout"].write(output)
                kwargs["stderr"].write(diagnostics)
                return child

            with patch.object(run.subprocess, "Popen", side_effect=launch), \
                    patch.object(run, "_command", side_effect=helper_error), \
                    self.assertRaises(run.TrialFailure) as error:
                run.windows(binary, root, {"SYSTEMROOT": temp, "PATH": "private"})
            if status is None:
                child.kill.assert_called_once_with()
            else:
                child.kill.assert_not_called()
            self.assertNotIn(temp, str(error.exception))
            self.assertNotIn("private", str(error.exception))
            return str(error.exception)

    def test_loader_failure_is_not_hidden_by_a_late_uia_attachment(self):
        for status in (0xC0000135, -1073741515):
            detail = self.windows_failure(status, RuntimeError("UIA attach line 8 ArgumentException"))
            self.assertIn("0xc0000135", detail)
            self.assertIn("DLL", detail)
            self.assertIn("mpv-parent=yes", detail)
            self.assertIn("mpv-beside=no", detail)
            self.assertIn("attach", detail)

    def test_failed_entry_point_keeps_the_original_exit_code_even_when_uia_lost_the_pid(self):
        detail = self.windows_failure(3221225785, RuntimeError("UIA attach line 9 ArgumentException"))
        self.assertIn("exit 3221225785", detail)
        self.assertIn("0xc0000139", detail)
        self.assertIn("STATUS_ENTRYPOINT_NOT_FOUND", detail)
        self.assertNotIn("STATUS_DLL_NOT_FOUND", detail)
        self.assertIn("0/6", detail)
        self.assertIn("attach", detail)

    def test_native_failure_still_rejects_a_complete_report_when_the_helper_succeeds(self):
        detail = self.windows_failure(3221225785, None, output=REPORT)
        self.assertIn("exit 3221225785", detail)
        self.assertIn("0xc0000139", detail)
        self.assertIn("6/6", detail)

    def test_linux_session_applies_linux_player_environment_for_mpv_lib_dir(self):
        from contextlib import nullcontext
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            binary = root / "ui_gallery"
            binary.write_bytes(b"elf")
            base_env = {"DISPLAY": ":99", "DBUS_SESSION_BUS_ADDRESS": "unix:path=/tmp/bus"}
            enriched = dict(base_env, LD_LIBRARY_PATH="/opt/mpv/lib")
            with (
                patch.dict(run.os.environ, {"MPV_LIB_DIR": "/opt/mpv/lib"}, clear=False),
                patch.object(run, "desktop", return_value=nullcontext((None, base_env))),
                patch.object(run, "accessibility_address", return_value="unix:path=/tmp/a11y"),
                patch.object(run, "Bus", return_value=Mock(close=Mock())),
                patch.object(run, "linux_player_environment", return_value=enriched) as player_env,
            ):
                with run.session_env(root, "linux-x11", binary) as env:
                    self.assertEqual(env["LD_LIBRARY_PATH"], "/opt/mpv/lib")
            player_env.assert_called_once_with(binary, base_env, "/opt/mpv/lib")

    def test_windows_launch_errors_do_not_start_uia_or_leak_the_argv(self):
        error = OSError(5, "private")
        error.winerror = 193
        with tempfile.TemporaryDirectory() as temp, patch.object(run.subprocess, "Popen", side_effect=error), \
                patch.object(run, "_command") as helper, self.assertRaises(run.TrialFailure) as failed:
            run.windows(Path(temp, "ui_gallery.exe"), Path(temp), {"SYSTEMROOT": temp})
        self.assertIn("Windows launch OS error 193", str(failed.exception))
        self.assertNotIn("private", str(failed.exception))
        self.assertNotIn(temp, str(failed.exception))
        helper.assert_not_called()

    def test_closed_gallery_failure_reports_progress_and_only_known_reasons(self):
        details = self.windows_failure(
            1, RuntimeError("private"), output=b"\n".join(REPORT.splitlines()[:2]) + b"\n",
            diagnostics=b"private\niris-gallery-faults failed: no live accessibility tree with a focused submit button\n",
        )
        self.assertIn("2/6", details)
        self.assertIn("accessibility", details)
        self.assertIn("exit 1", details)

    def test_late_uia_failure_blocks_even_a_complete_report_without_echoing_errors(self):
        detail = self.windows_failure(0, RuntimeError("UIA private line 6 Secret"), output=REPORT)
        self.assertIn("UIA", detail)
        self.assertIn("6/6", detail)
        self.assertNotIn("Secret", detail)
        timeout = self.windows_failure(None, RuntimeError("profile probe timed out"))
        self.assertIn("timeout", timeout)

    def test_os_and_bus_startup_failures_do_not_echo_private_tool_errors(self):
        # Exercise the Linux callbacks with the native temporary directory.
        # Faking sys.platform would force /tmp even on Windows.
        with tempfile.TemporaryDirectory() as temp, patch.dict(run.HOST, {"linux-x11": run.sys.platform}):
            binary = Path(temp, "ui_gallery")
            binary.touch()
            for error, expected in ((FileNotFoundError(2, "private"), "desktop"),
                                    (RuntimeError("private"), "bus")):
                with self.subTest(expected=expected), \
                        patch.object(run, "desktop") as desktop, \
                        patch.object(run, "accessibility_address", side_effect=error) as address, \
                        redirect_stderr(io.StringIO()) as log:
                    if expected == "desktop":
                        desktop.side_effect = error
                    else:
                        desktop.return_value.__enter__.return_value = (None, {"DBUS_SESSION_BUS_ADDRESS": "private"})
                    self.assertEqual(run.main(["--bin", str(binary), "--session", "linux-x11"]), 1)
                    self.assertIn(expected, log.getvalue())
                    self.assertNotIn("private", log.getvalue())
                    desktop.assert_called_once()
                    if expected == "desktop":
                        address.assert_not_called()
                    else:
                        address.assert_called_once_with("private")


class PowerFlags(unittest.TestCase):
    def test_power_context_only_returns_coarse_flags_and_is_optional(self):
        def read(buffer):
            # AC present, battery percentage private and power saver off.
            buffer._obj[:4] = (1, 4, 17, 0)
            return 1

        host = Mock()
        host.name = "nt"
        with patch.object(run, "os", host), patch.object(run.c, "windll", create=True) as api:
            api.kernel32.GetSystemPowerStatus.side_effect = read
            self.assertEqual(run.power_context(), "ac=online saver=off")
            api.kernel32.GetSystemPowerStatus.side_effect = OSError("private")
            self.assertEqual(run.power_context(), "power=unknown")


if __name__ == "__main__":
    unittest.main()
