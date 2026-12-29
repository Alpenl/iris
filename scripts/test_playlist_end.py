"""Offline playback traces for the manual playlist's final row."""
import json
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch

UI = runpy.run_path(str(Path(__file__).with_name("test-window-interactions.py")))
check_end = UI["check_playlist_end"]


class Clip:
    """A four-fps clip. Commands always succeed, even in the failing traces."""
    media_is_ready = UI["IrisHarnessSession"].media_is_ready
    pause_playback = UI["IrisHarnessSession"].pause_playback

    def __init__(self, path, queue, fault):
        self.path, self.queue, self.fault = path, queue, fault
        self.commands = []
        self.now = 0
        self.opened = self.paused = self.resumed = False
        self.landing = self.elapsed = 0

    def monotonic(self):
        return self.now

    def sleep(self, interval):
        self.now += 0.25
        if self.resumed:
            self.elapsed += 0.25

    def send(self, command):
        self.command = command
        if command == "interaction" or command == "state":
            return
        self.commands.append(command)
        if command.startswith("double-click "):
            self.opened = True
        elif command == "mpv set pause yes":
            self.paused = self.fault != "pause ignored"
        elif command.startswith("mpv seek "):
            self.landing = 0 if self.fault == "seek ignored" else float(command.split()[2])
        elif command == "mpv set pause no":
            self.paused = self.fault == "resume ignored"
            self.resumed = True
            if self.fault == "changed queue":
                data = json.loads(self.queue.read_text())
                data["items"][-1]["uri"] = "replaced"
                self.queue.write_text(json.dumps(data))

    def wait_for(self, prefix):
        if self.command == "interaction":
            state = dict(window_id=1 + (self.finished and self.fault == "wrong window"),
                         committed_generation=1 + (self.opened and self.fault != "old load")
                         + (self.finished and self.fault == "reopened"),
                         queue_rows={str(i): dict(x=20, y=80 + 34 * i, w=200, h=34) for i in range(2)},
                         photo_native=False, media_ready=not (self.finished and self.fault == "loading"))
            return 0, prefix + json.dumps(state)
        if self.command == "state":
            # The host can observe the automatic pause after the backend does.
            paused = self.elapsed > 100 - self.landing and self.fault != "host playing"
            return 0, prefix + f"pos=99.75 dur=100.00 paused={str(paused).lower()} vol=50"
        return 0, "[iris/control] " + self.command + " ok"

    @property
    def finished(self):
        return self.fault == "prior EOF" or self.elapsed >= 100 - self.landing

    def get_prop(self, prop):
        path = "other.mp4" if self.finished and self.fault == "wrong clip" else str(self.path)
        position = self.landing if self.fault == "stalled" else min(99.75, self.landing + self.elapsed)
        if self.fault == "one step" and not self.finished:
            position = min(position, self.landing + 0.25)
        if self.fault == "replay" and self.elapsed >= 1:
            position = 0
        return {"path": path, "video-params/w": "256", "duration": "100",
                "pause": "yes" if self.paused or self.finished else "no",
                "eof-reached": "yes" if self.finished else "no",
                "seeking": "yes" if self.fault == "seeking" else "no",
                "time-pos": str(position)}[prop]

    def query_ui_line(self):
        return "queue=2 "


class PlaylistEndTests(unittest.TestCase):
    def observe(self, fault=None):
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        queue = directory / "queue.json"
        expected = ["first.mp4", "last.mp4"]
        queue.write_text(json.dumps({"items": [dict(title=name, uri=name) for name in expected]}))
        clip = Clip(directory / expected[-1], queue, fault)
        with patch.dict(check_end.__globals__, time=clip):
            report = check_end(clip, 100, clip.path, queue, expected)
        self.assertEqual(clip.commands.count("double-click 100 131"), 1)
        self.assertEqual(clip.commands.count("mpv set pause yes"), 1)
        self.assertEqual(clip.commands.count("mpv set pause no"), 1)
        self.assertEqual(sum(c.startswith("mpv seek ") for c in clip.commands), 1)
        return report

    def test_progress_to_the_last_frame(self):
        report = self.observe()
        self.assertEqual((report["window"], report["generation"]), (1, 2))
        self.assertGreaterEqual(report["samples"], 2)
        self.assertLess(*report["playing_s"])
        self.assertGreater(report["playing_s"][-1], report["landed_s"])
        self.assertEqual(report["eof_s"], 99.75)
        self.assertNotIn("mp4", json.dumps(report))

    def test_command_acknowledgements_cannot_confirm_completion(self):
        for fault, reason in [
            ("prior EOF", "EOF before resume"), ("pause ignored", "pause baseline"),
            ("resume ignored", "resume"), ("seek ignored", "settled seek"), ("seeking", "settled seek"),
            ("stalled", "clock progression"), ("old load", "new load"), ("reopened", "generation"),
            ("wrong clip", "path"), ("wrong window", "window"), ("loading", "readiness"),
            ("changed queue", "manual queue"), ("one step", "clock progression"),
            ("replay", "clock reversed"), ("host playing", "natural queue end"),
        ]:
            with self.subTest(fault=fault), self.assertRaisesRegex(AssertionError, reason):
                self.observe(fault)


if __name__ == "__main__":
    unittest.main()
