"""Playback scheduling only. The individual drivers test pixels, input and profile cleanup."""
import contextlib
import io
import os
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import dev  # noqa: E402


def result(*rows, code=0, diagnostics=""):
    return subprocess.CompletedProcess([], code, "".join(row + "\r\n" for row in rows), diagnostics)


def native(session, *, two=False):
    backend = "native" if session == "macos" else "software"
    if two:
        rows = ["new window focused", "both clocks advanced", "second paused alone",
                "second advanced during first close", "first released, second advanced", "quit both windows"]
        summary = f"Verified {session} independent playback, focus, single-window closure and quit"
    else:
        rows = ["red frame 224 0 0", "paused once", "blue frame 0 0 224",
                "time field caret queried", "keyboard focus restored", "resumed once"]
        summary = f"Verified {session} window, decoded frames, keyboard and cleanup"
    return result(f"iris-probe: backend {session} {backend}", *("iris-probe: " + row for row in rows),
                  "iris-probe: shutdown finished", summary)


class FailureSummary(unittest.TestCase):
    def test_report_only_recognized_uia_phases_and_never_raw_child_text(self):
        from playback_probes import failure

        line = "private UIA failed (UIA plugin-inventory line 69 RuntimeException)"
        base = "profile_uia exited with status 1"
        self.assertEqual(failure("profile_uia", 1, line + "\r\n"),
                         base + " (private, plugin-inventory, line 69)")
        for text in ["path/to/private", line + "\nmore", line.replace("plugin-inventory", "private-name"),
                     line.replace("69", "123456"), line.replace("private", "external")]:
            self.assertEqual(failure("profile_uia", 1, text), base)
        self.assertEqual(failure("gallery_uia", 1, line), "gallery_uia exited with status 1")


class Sessions(unittest.TestCase):
    def setUp(self):
        self.log = self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        self.enterContext(contextlib.redirect_stderr(self.log))
        self.host = self.enterContext(patch.object(dev, "host", return_value=("linux", "x86_64")))
        self.enterContext(patch.object(dev.dev_disk, "check_build_space", side_effect=AssertionError))
        self.run = self.enterContext(patch.object(subprocess, "run"))
        self.binary = str(Path(__file__).resolve())  # Present, never launched.
        self.args = ["test", "playback", "--bin", self.binary, "--session"]

    def commands(self):
        return [call.args[0] for call in self.run.call_args_list]

    def command(self, script, *args):
        return [sys.executable, "-B", f"scripts/probe_{script}.py", "--bin", self.binary, *args]

    def test_each_linux_session_runs_both_window_counts_with_the_same_display(self):
        for session, extra in (("linux-x11", []), ("linux-wayland", []), ("linux-wayland", ["--weston"])):
            with self.subTest(session=session, extra=extra), patch.dict(os.environ, {"MPV_LIB_DIR": "/sdk/lib"}):
                self.run.reset_mock()
                reports = [native(session), native(session, two=True)]
                if extra:
                    reports[0].stderr = "Weston startup log\n"
                self.run.side_effect = reports
                self.assertEqual(dev.main([*self.args, session, *extra]), 0)
                single = self.command("native_window", "--session", session, *extra)
                self.assertEqual(self.commands(), [single, [*single, "--two-windows"]])
                for invocation in self.run.call_args_list:
                    env = invocation.kwargs["env"]
                    self.assertEqual(env["MPV_LIB_DIR"], "/sdk/lib")
                    self.assertEqual(env.get("LD_LIBRARY_PATH"), os.environ.get("LD_LIBRARY_PATH"))

    def test_failure_even_if_driver_or_last_probe_would_otherwise_report_success(self):
        session = "linux-x11"
        good = native(session)
        end = "iris-probe: shutdown finished\r\n"
        for bad in (result(), native("linux-wayland"), native(session, two=True),
                    subprocess.CompletedProcess([], 0, good.stdout.rstrip(), ""),
                    result(good.stdout.replace("backend linux-x11", "backend linux-wayland").rstrip()),
                    result(good.stdout.replace("backend linux-x11 software", "backend linux-x11 none").rstrip()),
                    result("iris-probe: backend linux-x11 software", good.stdout.rstrip()),
                    result(good.stdout.rstrip(), code=9),
                    result(good.stdout.rstrip(), diagnostics="iris-probe failed: private-detail"),
                    result(good.stdout.rstrip(), diagnostics="iris-next-dev: private-detail"),
                    result(good.stdout.rstrip(), diagnostics="iris-probe: shutdown finished"),
                    result("iris-probe failed: private-detail", good.stdout.rstrip()),
                    result("iris-next-dev: private-detail", good.stdout.rstrip()),
                    result(good.stdout.replace(end, "").rstrip()),
                    result(good.stdout.replace(end, end * 2).rstrip()),
                    result(*good.stdout.splitlines()[:-1]),
                    result(good.stdout.rstrip(), good.stdout.splitlines()[-1])):
            with self.subTest(output=bad.stdout, code=bad.returncode):
                self.run.side_effect = [bad, native(session, two=True)]
                self.assertNotEqual(dev.main([*self.args, session]), 0)
        self.run.side_effect = [good, result()]
        self.assertNotEqual(dev.main([*self.args, session]), 0)
        self.assertNotIn("private-detail", self.log.getvalue())

    def test_macos_video_modes_photo_and_two_windows_are_distinct(self):
        self.host.return_value = "macos", "arm64"
        flags = ("--require-surface", "--require-software", "--simulate-surface-loss", "--simulate-release-error")
        surface = "iris-probe: output iosurface"
        software = "iris-probe: output software"
        videos = [
            result(*events, "iris-probe: shutdown finished", "Verified macOS synthetic H.264 window and cleanup in 5.47s")
            for events in ((surface, surface), (software, software),
                           (surface, "iris-probe: injected surface loss", software),
                           (surface, "iris-probe: injected release failure", surface, "iris-probe: AX release pending"))
        ]
        photo = result("iris-probe: photo single 255 0 0 255 0 255 0 0 255", "iris-probe: shutdown finished",
                       "Verified composited photo samples, GPUI input, native AX controls and cleanup")
        self.run.side_effect = [*videos, photo, native("macos", two=True)]
        self.assertEqual(dev.main([*self.args, "macos"]), 0)
        self.assertEqual(self.commands(), [*(self.command("video", option) for option in flags),
                                           self.command("photo_window"),
                                           self.command("native_window", "--session", "macos", "--two-windows")])
        for bad in (photo, *videos[1:], result("Verified macOS synthetic H.264 window and cleanup in 5.47s"),
                    result(videos[0].stdout.replace("5.47s", "NaNs").rstrip())):
            self.run.side_effect = [bad, *videos[1:], photo, native("macos", two=True)]
            self.assertNotEqual(dev.main([*self.args, "macos"]), 0)
        for index in range(1, len(videos)):
            self.run.side_effect = [*videos[:index], videos[0], *videos[index + 1:], photo, native("macos", two=True)]
            self.assertNotEqual(dev.main([*self.args, "macos"]), 0)
        self.run.side_effect = [*videos, result(*photo.stdout.splitlines()[1:]), native("macos", two=True)]
        self.assertNotEqual(dev.main([*self.args, "macos"]), 0)

    def test_windows_checks_the_m2_receipt_and_each_uia_driver(self):
        self.host.return_value = "windows", "x86_64"
        primary = "Verified Windows UIA controls, focus, text, playback, retired nodes and cleanup"
        extra = "Verified M2 Tab order, audio controls, queue shortcuts and chapter navigation"
        reports = [native("windows"), native("windows", two=True), result(primary, extra),
                   result("Verified Windows UIA command and plugin panels, private isolation and automatic resume"),
                   result("Verified Windows gallery UIA selection, filmstrip, zoom, stale controls and missing-file recovery"),
                   result("Verified Windows UIA local feedback, peer drafts, private isolation and deletion after restart")]
        self.run.side_effect = reports
        with patch.dict(os.environ, {"MPV_LIB_DIR": "isolated-mpv"}):
            self.assertEqual(dev.main([*self.args, "windows"]), 0)
        single = self.command("native_window", "--session", "windows")
        self.assertEqual(self.commands(), [single, [*single, "--two-windows"], self.command("windows_uia", "--m2"),
                                           self.command("profile_uia"), self.command("gallery_uia"),
                                           self.command("feedback_uia")])
        for invocation in self.run.call_args_list:
            self.assertEqual(invocation.kwargs["env"]["PATH"].split(os.pathsep)[0], "isolated-mpv")
        for bad in (result(primary), result(extra, primary), result(primary, extra, extra)):
            self.run.side_effect = [*reports[:2], bad, *reports[3:]]
            self.assertNotEqual(dev.main([*self.args, "windows"]), 0)
        for index in range(3, len(reports)):
            with self.subTest(missing=index):
                self.run.side_effect = [*reports[:index], result(), *reports[index + 1:]]
                self.assertNotEqual(dev.main([*self.args, "windows"]), 0)

    def test_never_guess_a_session_binary_or_opt_in_to_an_unrequested_desktop(self):
        for invalid in (["test", "playback", "--bin", self.binary],
                        ["test", "playback", "--session", "linux-x11"],
                        ["test", "playback", "--weston"],
                        ["test", "photo", *self.args[2:], "linux-x11"],
                        [*self.args, "linux-x11", "--weston"], [*self.args, "windows"],
                        [*self.args, "linux-wayland", "--workspace"],
                        [*self.args, "linux-x11", "--desktop"],
                        [*self.args, "linux-x11", "--allow-desktop-capture"]):
            with self.subTest(invalid=invalid):
                self.assertNotEqual(dev.main(invalid), 0)
        self.assertEqual(dev.main([*self.args, "linux-wayland", "--weston", "--dry-run"]), 0)
        self.assertIn("--session linux-wayland --weston --two-windows", self.log.getvalue())
        self.run.assert_not_called()


if __name__ == "__main__":
    unittest.main()
