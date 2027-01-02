"""Deterministic video benchmark checks. No GUI, subprocesses, encoders or real media."""

from contextlib import redirect_stderr, redirect_stdout
import copy
import io
import json
from pathlib import Path
import tempfile
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch

if __package__:
    from . import bench_video as b
else:
    import bench_video as b


def colors(n, case="1080p60"):
    left, right = b.video.GUARDS[case]
    bits = "".join("G" if n & (1 << i) else "R" for i in range(10))
    return [list(b.video.PALETTE[k]) for k in left + bits + right]


class Window:
    """Timestamp acks at send time. Report projected positions before seeking ends."""

    def __init__(self, directory):
        self.private_dir = directory
        self.launch_started_ns = time.perf_counter_ns()
        self.timeout = b.TIMEOUT
        self.proc = self
        self.now = 1
        self.position = self.started = self.until = 0
        self.paused = False
        self.events = []
        self.activity = dict.fromkeys(b.ACTIVITY, 0)
        self.activity.update(held=False)
        self.backlog = self.shots = 0

    def tick(self):
        self.now += .0001
        return self.now

    def sleep(self, delay):
        self.now += delay

    reveal_dock = b.ui["IrisHarnessSession"].reveal_dock

    def query_ui_json(self):
        return dict(renders=1, window=dict(w=1200, h=660),
                    dock_visible=True, bounds=dict(dock=[0, 590, 1200, 70]))

    def send(self, command):
        verb, _, args = command.partition(" ")
        if verb == "open":
            self.path, self.started = args, self.now
            return
        if verb == "state":
            if not self.paused:
                self.position = self.now - self.started
            reply = (f"state pos={self.position:.2f} dur=16.00 paused={str(self.paused).lower()} "
                     "video=(1920, 1080) video_rect=Some([0,36,1200,624]) dock=None win=(1200,660) visibility=visible")
        elif verb == "interaction":
            reply = "interaction " + json.dumps(dict(
                media_ready=True, timeline=dict(x=10, y=600, w=1000, h=12),
                timeline_activity=self.activity, painted_preview=getattr(self, "hover", None)))
        else:
            self.position = (float(args.split()[0]) - 10) / 1000 * b.video.SECONDS
            self.until = self.now + .02
            if verb == "drag-start":
                self.activity["held"] = True
            elif verb == "drag-move":
                self.activity["drag_moves"] += 1
                self.activity["fast"] += 1
            elif verb == "drag-end":
                self.activity["held"] = False
                self.activity["exact"] += 1
            elif verb == "click":
                self.activity["exact"] += 1
            else:
                raise AssertionError(verb)
            reply = command if verb == "click" else verb + " ok"
        self.events.append((self.tick(), b.bench.PREFIX + reply))
        self.backlog = max(self.backlog, len(self.events))

    def wait_for(self, prefix, *_):
        stamp, line = self.events.pop(0)
        if not line.startswith(prefix):
            raise AssertionError(line)
        return stamp, line

    def move_mouse(self, x, y):
        if x > 950 and y == 606:
            self.hover = dict(id=1, bucket=15)

    def send_key(self, key):
        self.position = 0
        return key == "shift-left"

    def pause_playback(self):
        self.paused = True
        return True

    def get_prop(self, prop):
        return {"path": self.path, "vo-configured": "yes", "video-out-params/dw": "1920",
                "video-out-params/dh": "1080", "pause": "yes" if self.paused else "no",
                "seeking": "yes" if self.now < self.until else "no", "time-pos": str(self.position),
                "frame-drop-count": "1"}.get(prop)

    def snap(self, _path):
        self.shots += 1
        self.frame = 23 if self.now < self.until else round(self.position * b.video.FPS)
        self.sleep(.15)
        return True


class VideoBenchmark(unittest.TestCase):
    def sample(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        data = dict(schema=b.SCHEMA, label="test", capture="own-window", cases=["1080p60"], runs=1, hwdec="auto-safe",
                    binary=dict(build="debug", arch="arm64", source_commit="a" * 40, sha256="b" * 64),
                    harness=dict.fromkeys(b.HARNESSES, "c" * 64), host={"test": True},
                    fixtures=dict.fromkeys(b.video.CASES, {"sha256": "d" * 64}), samples=[])
        for run, case, mode in b.schedule(data):
            row = {"pass": mode, "case": case, "run": run, "actions": []}
            data["samples"].append(row)
            window = Window(root)
            with (patch.object(b.time, "perf_counter", window.tick), patch.object(b.time, "sleep", window.sleep),
                  patch.object(b.bench, "prepare_window", lambda _, r: r.update(top_at_start=True, visibility_at_start="visible", capture="own-window")),
                  patch.object(b.bench, "decode_snapshot", return_value=SimpleNamespace(width=1200, height=660)),
                  patch.object(b.video, "colors", lambda *_: colors(window.frame)),
                  patch.dict(b.perf.JIT, sample_process_metrics=lambda _: (4096, None, window.now / 2))):
                b.exercise(window, root / f"{case}.mp4", row)
            self.assertEqual(window.backlog, 28)
            self.assertEqual(window.shots > 0, mode == "presentation")
        data["receipt_sha256"] = b.perf.receipt_digest(data)
        return root, data

    def test_observed_frame_and_queue_drain_are_independent_from_cached_time(self):
        root, data = self.sample()
        single = data["samples"][0]["actions"][1]
        self.assertEqual(single["probes"][0]["seeking"], "yes")
        self.assertAlmostEqual(single["probes"][0]["pos"], single["target"], delta=.0001)
        self.assertGreater(single["mpv_ms"], single["cache_ms"] + 24)
        drag = data["samples"][1]["actions"][-2]
        self.assertEqual([f["frame"] for f in drag["frames"]], [23, 402])
        self.assertLess(drag["pixels_ms"], drag["probes"][0]["start_ms"])
        raw = root / "test.json"
        raw.write_text(json.dumps(data), encoding="utf-8")
        original = raw.read_bytes()
        with (patch.object(b.video, "fixtures", return_value=data["fixtures"]), patch.object(b, "capture") as launch,
              patch.object(b.subprocess, "Popen") as process, redirect_stdout(io.StringIO()) as out):
            self.assertEqual(b.main(["verify", "test", "--results-dir", str(root)]), 0)
            self.assertIn("CPU 50.0%", out.getvalue())
            self.assertIn("decoder-frame-drop-count Δ None", out.getvalue())
            launch.assert_not_called()
            process.assert_not_called()
        self.assertEqual(raw.read_bytes(), original)
        self.assertEqual(list(root.iterdir()), [raw])

    def test_reject_stale_controls_pixels_and_mpv_even_with_recomputed_digest(self):
        _, original = self.sample()
        for problem in ("path", "stale", "mpv", "drag", "keyboard"):
            with self.subTest(problem=problem):
                data = copy.deepcopy(original)
                drag, key = data["samples"][1]["actions"][-2:]
                if problem == "path":
                    drag["path_match"] = False
                elif problem == "stale":
                    drag["frames"][-1].update(frame=23, rgb=colors(23))
                elif problem == "mpv":
                    drag["probes"][-1]["confirmed"] = "yes"
                elif problem == "drag":
                    drag["inputs"].pop()
                else:
                    key["activity"]["exact"] += 1
                data["receipt_sha256"] = b.perf.receipt_digest(data)
                with self.assertRaises(ValueError):
                    b.verify(data, original["fixtures"])

    def test_resolution_and_frame_cannot_be_faked_by_a_flat_color(self):
        self.assertEqual(b.video.marker(colors(681), "1080p60"), 681)
        for swatches in (colors(681, "2160p60"), colors(960), [[0, 0, 0]] * 12):
            self.assertIsNone(b.video.marker(swatches, "1080p60"))

    def test_predicted_target_with_unfinished_seek_expires_without_reissuing_input(self):
        with tempfile.TemporaryDirectory() as root:
            window = Window(Path(root))
            path = Path(root) / "1080p60.mp4"
            window.send(f"open {path}")
            window.paused = True
            window.position, window.until = 11.35, 20
            action = dict(name="single", target=window.position)
            with (patch.object(b.time, "perf_counter", window.tick), patch.object(b.time, "sleep", window.sleep),
                  self.assertRaises(TimeoutError)):
                b.observe(window, path, 1, action, False, None)
            self.assertEqual(window.activity["exact"], 0)
            self.assertEqual(window.shots, 0)
            self.assertLessEqual(window.now, 1 + b.TIMEOUT + .001)
            self.assertIn("cache_ms", action)
            self.assertNotIn("mpv_ms", action)
            self.assertGreater(len(action["probes"]), 1)
            self.assertTrue(all(q["seeking"] == "yes" for q in action["probes"]))

    def test_windows_requires_explicit_desktop_capture_before_opening_any_process(self):
        with (patch.object(b, "os", SimpleNamespace(name="nt")), patch.object(b, "capture") as launch,
              redirect_stderr(io.StringIO()) as log, self.assertRaises(SystemExit)):
            b.main(["capture", "test"])
        launch.assert_not_called()
        self.assertIn("--allow-desktop-capture", log.getvalue())

    def test_capture_rejects_iris_next_head_checkout_without_frozen_crate(self):
        out = Path(self.enterContext(tempfile.TemporaryDirectory()))
        with (
            # Keep pathlib on the real host when simulating the capture platform.
            patch.object(b, "sys", SimpleNamespace(platform="darwin")),
            patch.object(b, "os", SimpleNamespace(name="posix")),
            redirect_stderr(io.StringIO()) as log,
            self.assertRaises(SystemExit),
        ):
            b.main(["capture", "test", "--results-dir", str(out)])
        self.assertIn("frozen 0.0.67 checkout", log.getvalue())

    def test_bench_workbench_clears_stale_frame_disables_auto_update_and_rejects_next_checkout(self):
        if __package__:
            from . import bench_workbench as wb
        else:
            import bench_workbench as wb

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            stale = root / "frame.png"
            stale.write_bytes(b"stale")
            seen_exists = []

            class FakeSession:
                private_dir = root

                def snap(self, path):
                    seen_exists.append(path.exists())
                    return False

            with patch.object(wb.os, "name", "posix"):
                with self.assertRaisesRegex(RuntimeError, "window snapshot failed"):
                    wb.red(FakeSession())
            self.assertEqual(seen_exists, [False])
            self.assertFalse(stale.exists())

            argv = [
                "bench_workbench.py", "--baseline", "/bin/true", "--candidate", "/bin/true",
                "--movie", "/bin/true", "--output", str(root / "out.json"),
            ]
            with (
                patch.object(wb.sys, "platform", "darwin"),
                patch.object(wb.os, "name", "posix"),
                patch.object(wb.sys, "argv", argv),
                redirect_stderr(io.StringIO()) as err,
                self.assertRaises(SystemExit) as raised,
            ):
                wb.main()
            self.assertNotEqual(raised.exception.code, 0)
            self.assertIn("frozen 0.0.67 checkout", err.getvalue())

        seen_settings = []

        class StopHarness:
            def __init__(self, _binary, *, profile, log_path):
                seen_settings.append((Path(profile.name) / "settings.conf").read_text(encoding="utf-8"))
                raise RuntimeError("stop-after-settings")

        with patch.dict(wb.ui, {"IrisHarnessSession": StopHarness}):
            with self.assertRaisesRegex(RuntimeError, "stop-after-settings"):
                wb.measure(Path("/bin/true"), Path("/bin/true"), {})
        self.assertEqual(seen_settings, ["auto_update = off\n"])


if __name__ == "__main__":
    unittest.main()
