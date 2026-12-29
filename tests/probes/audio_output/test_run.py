"""Offline protocol tests. Never open a player, device or desktop."""

from contextlib import redirect_stderr, redirect_stdout
import io
from pathlib import Path
import subprocess
import unittest
from unittest.mock import MagicMock, patch
import wave

import run


def marker(text):
    return run.PREFIX + text.encode("ascii") + b"\n"


ROWS = [
    "ready 0 500 3 0 2 48000 pcm",
    "switched 100 600 3 1 2 48000 pcm",
    "moving 400 900 3 1 2 48000 pcm",
    "missing 800 1300 2 -1 0 0 none",
    "recovered 1100 1500 2 0 2 44100 pcm",
    "continued 1400 1800 2 0 2 44100 pcm",
]


class EvidenceTests(unittest.TestCase):
    def test_both_modes_require_a_complete_clean_exit(self):
        for unplug in (False, True):
            trace = run.Trace(unplug)
            for row in ROWS[:6 if unplug else 3]:
                with self.assertRaises(RuntimeError):
                    trace.finish(0)
                self.assertTrue(trace.read(marker(row)).startswith(row.split()[0]))
            trace.finish(0)
            with self.assertRaises(RuntimeError):
                trace.finish(2)
            with self.assertRaises(RuntimeError):
                trace.read(marker(ROWS[-1]))

    def test_interruptions_and_fabricated_progress_do_not_complete_the_trial(self):
        for index, bad in [
            (0, "ready 0 500 1 0 2 48000 pcm"),
            (0, "ready 0 500 3 0 0 0 none"),
            (1, "switched 100 600 3 0 2 48000 pcm"),
            (1, "switched 100 600 3 1 0 0 pcm"),
            (1, "switched 100 600 3 1 2 48000 ac3"),
            (2, "moving 400 610 3 1 2 48000 pcm"),
            (2, "moving 400 900 3 0 2 48000 pcm"),
            (2, "moving 400 5400 3 1 2 48000 pcm"),
            (2, "moving 110 900 3 1 2 48000 pcm"),
            (2, "moving 5200 900 3 1 2 48000 pcm"),
            (3, "missing 800 1300 3 -1 0 0 none"),
            (3, "missing 800 1300 2 0 2 48000 pcm"),
            (4, "recovered 1100 1500 2 2 2 44100 pcm"),
            (5, "continued 1400 0 2 0 2 44100 pcm"),
            (1, ROWS[2]),
        ]:
            with self.subTest(bad=bad):
                trace = run.Trace(True)
                for row in ROWS[:index]:
                    trace.read(marker(row))
                with self.assertRaises(RuntimeError):
                    trace.read(marker(bad))

    def test_failures_do_not_echo_arbitrary_device_names_or_paths(self):
        trace = run.Trace(False)
        self.assertIsNone(trace.read(b"debug: /private/headphones\n"))
        for bad in ["ready 0 500 2 1 2 48000 headphones", "unavailable /private/headphones",
                    "rejected 0 500 3 -1 0 0 none", "interference 0 500 3 -1 0 0 none"]:
            with self.assertRaises(RuntimeError) as caught:
                trace.read(marker(bad))
            self.assertNotIn("headphones", str(caught.exception))

    def test_bad_trace_stops_and_reaps_only_the_spawned_child(self):
        child = MagicMock()
        child.stdout = io.BytesIO(marker("unavailable 0 500 0 -1 0 0 none"))
        child.poll.return_value = None
        with patch.object(run.threading, "Timer") as timer, self.assertRaises(RuntimeError):
            run.observe(child, False)
        timer.return_value.cancel.assert_called_once()
        child.kill.assert_called_once()
        child.wait.assert_called_once_with(timeout=5)


class ConsentTests(unittest.TestCase):
    args = ["--bin", __file__, "--allow-device-probe"]

    def setUp(self):
        self.enterContext(redirect_stdout(io.StringIO()))
        self.enterContext(redirect_stderr(io.StringIO()))
        self.enterContext(patch.dict(run.os.environ, {
            "IRIS_SETTINGS": "old", "IRIS_DATA_DIR": "old", "IRIS_CONTROL": "old",
            "IRIS_PROBE_OUTPUT": "two-windows", "WAYLAND_DISPLAY": "test",
        }, clear=True))
        self.command = self.enterContext(patch.object(subprocess, "run"))
        self.player = self.enterContext(patch.object(subprocess, "Popen"))
        self.tty = self.enterContext(patch.object(run.sys.stdin, "isatty", return_value=True))
        self.answer = self.enterContext(patch("builtins.input", return_value="TRACE"))

    def test_no_implicit_or_noninteractive_start(self):
        for argv in [[], self.args[:-1], self.args[:-1] + ["--allow-device"]]:
            with self.assertRaises(SystemExit):
                run.main(argv)
        with self.assertRaises(RuntimeError):
            run.main(self.args + ["--unplug"])
        self.answer.return_value = ""
        with self.assertRaises(RuntimeError):
            run.main(self.args)
        self.tty.return_value = False
        self.answer.return_value = "TRACE"
        with self.assertRaises(RuntimeError):
            run.main(self.args)
        self.command.assert_not_called()
        self.player.assert_not_called()

    def test_unrecognized_binary_stops_before_playback(self):
        self.command.return_value = subprocess.CompletedProcess([], 0, b"ordinary release")
        with self.assertRaisesRegex(RuntimeError, "Devtools"):
            run.main(self.args)
        self.assertEqual(self.command.call_args.args[0][1:], ["--check-startup", "--private-window"])
        self.player.assert_not_called()

    def test_isolated_environment_and_only_a_silent_fixture(self):
        self.command.return_value = subprocess.CompletedProcess(
            [], 0, b"iris-next-dev: startup ok, private window, idle, closed\n")
        self.answer.return_value = "UNPLUG"
        child = self.player.return_value.__enter__.return_value
        child.stdout = io.BytesIO(b"".join(map(marker, ROWS)))
        child.wait.return_value = 0
        child.poll.return_value = 0

        def inspect(argv, **options):
            exe, literal, path = argv
            self.assertEqual(exe, Path(__file__).resolve())
            self.assertEqual(literal, "--")
            self.assertEqual(path, options["cwd"] / "silence.wav")
            env = options["env"]
            self.assertEqual(env["IRIS_PROBE_OUTPUT"], "audio-output-removal")
            for key in ("IRIS_SETTINGS", "IRIS_DATA_DIR", "IRIS_CONTROL"):
                self.assertNotIn(key, env)
            for key in ("TMP", "TEMP", "HOME", "TMPDIR", "APPDATA", "XDG_CONFIG_HOME"):
                self.assertEqual(env[key], str(path.parent))
            self.assertTrue(path.parent.name.startswith("iris-audio-output-"))
            with wave.open(str(path), "rb") as clip:
                self.assertEqual((clip.getnchannels(), clip.getsampwidth(), clip.getframerate()),
                                 (2, 2, 48_000))
                self.assertEqual(clip.getnframes(), 48_000)
                self.assertEqual(clip.readframes(48_000), bytes(48_000 * 4))
            return self.player.return_value

        self.player.side_effect = inspect
        self.assertEqual(run.SECONDS, 90)
        with patch.object(run, "SECONDS", 1), patch.object(run.threading, "Timer"):
            # Keep this test file under 200 KiB and all fake observations under a second.
            child.stdout = io.BytesIO(b"".join(
                marker(row) for row in [
                    "ready 0 0 3 0 2 48000 pcm",
                    "switched 100 100 3 1 2 48000 pcm",
                    "moving 400 400 3 1 2 48000 pcm",
                    "missing 500 500 2 -1 0 0 none",
                    "recovered 600 600 2 0 2 44100 pcm",
                    "continued 900 900 2 0 2 44100 pcm",
                ]
            ))
            run.main(self.args + ["--unplug"])
        self.player.assert_called_once()
        child.kill.assert_not_called()
        self.assertFalse(self.player.call_args.kwargs["cwd"].exists())


if __name__ == "__main__":
    unittest.main()
