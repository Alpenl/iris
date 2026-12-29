"""Offline adversarial transcripts. These fixtures are never performance samples."""
from copy import deepcopy
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import bench_video_interaction as bench
else:
    import bench_video_interaction as bench


def transcript(nonce, delay, elapsed):
    sent = delay * 1000 + 5
    return [
        "iris-probe: backend windows hardware",
        "iris-probe: red frame 240 5 15",
        "iris-probe: paused once",
        f"iris-seek: {nonce} {delay} true x86_64 960 540 1.5 software "
        f"400000 5400000 5 {sent} {sent + 1} {elapsed - 1} {elapsed}",
        "iris-probe: blue frame 1 2 250",
        "iris-probe: time field caret queried",
        "iris-probe: keyboard focus restored",
        "iris-probe: resumed once",
        "iris-probe: shutdown finished",
    ]


class InteractionTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def test_wrong_timing_old_frame_and_unreleased_profile_rejected(self):
        nonce = "abcdef1234567890"
        rows = transcript(nonce, 250, 275000)
        output = "\n".join(rows)
        bench.read_trial("windows", nonce, 250, 0, output, "", self.root)
        for bad in (
            output.replace(nonce, "0" * 16),
            output.replace("250005", "250004"),
            output.replace("250006", "250004"),
            output.replace("274999", "275001"),
            output.replace("5400000", "5900000"),
            output.replace("1 2 250", "250 2 1"),
            output.replace(rows[3], ""),
            output.replace(rows[3], rows[3] + "\n" + rows[3]),
            "\n".join(rows[:2] + [rows[3], rows[2]] + rows[4:]),
            output.replace("shutdown finished", "shutdown started"),
            output + "\niris-probe failed: late error",
        ):
            with self.subTest(output=bad), self.assertRaises((ValueError, RuntimeError)):
                bench.read_trial("windows", nonce, 250, 0, bad, "", self.root)
        (self.root / "iris-next-dev-leaked").mkdir()
        with self.assertRaises(RuntimeError):
            bench.read_trial("windows", nonce, 250, 0, output, "", self.root)

    def test_strict_noise_and_relative_criteria_can_each_suppress_a_false_alarm(self):
        # Two noise controls, reference and injected series, expressed in microseconds.
        self.assertFalse(bench.contrast([[5, 5], [5, 5], [100, 100], [110, 110]])["signal"]["p50"])
        self.assertFalse(bench.contrast([[5, 5], [25, 25], [100, 100], [120, 120]])["signal"]["p50"])
        self.assertTrue(bench.contrast([[5, 5], [25, 25], [100, 100], [121, 121]])["signal"]["p50"])
        self.assertIsNone(bench.contrast([[5, 5], [5, 5], [0, 0], [110, 110]])["signal"]["p95"])

    def test_predeclared_full_schedule_and_p95_detect_only_a_tail_regression(self):
        order = list(bench.plan(30, 175))
        self.assertEqual(order[:60], [("noise_a", 0), ("noise_b", 0)] * 30)
        self.assertEqual(order[60:], [("control", 0), ("delayed", 175)] * 30)
        for pairs, delay in ((1, 250), (101, 250), (5, False), (2, 0), (2, 1001)):
            with self.assertRaises(ValueError):
                list(bench.plan(pairs, delay))
        control = [100] * 30
        tail = bench.contrast([control, control, control, [100] * 28 + [120, 160]])
        self.assertEqual(tail["delayed"], {"n": 30, "p50": 100, "p95": 120, "worst": 160})
        self.assertEqual(tail["signal"], {"p50": False, "p95": True})

    def trial(self, elapsed):
        binary = self.root / "unit-test"
        binary.write_bytes(b"offline fixture")
        output = self.root / "test.json"
        values = iter(elapsed)

        def isolated(command, *, cwd, env, **kwargs):
            self.assertEqual(command[1], "--probe-video")
            self.assertEqual(bench.perf.digest(command[2]), bench.CLIP_SHA256)
            self.assertEqual(env["HOME"], str(cwd))
            marker, nonce, delay = env["IRIS_PROBE_OUTPUT"].split(":")
            self.assertEqual(marker, "seek")
            elapsed = next(values)
            if elapsed is None:
                raise subprocess.TimeoutExpired(command, 35)
            stdout = "\n".join(transcript(nonce, int(delay), elapsed))
            return subprocess.CompletedProcess(command, 0, stdout, "")

        with patch.object(bench, "platform_session", return_value=True), \
             patch.object(bench.perf, "host", return_value={"system": "offline"}), \
             patch.object(bench.time, "perf_counter_ns", side_effect=range(0, 20_000_000_000, 1_000_000_000)), \
             patch.object(bench.subprocess, "run", side_effect=isolated):
            bench.capture(binary, "windows", 2, 250, output)
        return bench.load(output)

    def test_same_binary_controls_then_alternating_challenge_and_recomputation(self):
        data = self.trial([20000, 22000, 24000, 19000, 22000, 270000, 20000, 267000])
        report = bench.verify(data)
        self.assertEqual(report["status"], "detected")
        self.assertEqual(report["scope"], "smoke")
        self.assertEqual(report["verified_us"]["delta_us"]["p50"], 247500)
        self.assertEqual(report["verified_us"]["noise_us"]["p95"], 2000)
        for mutation in ("token", "backend", "decoder", "viewport", "order", "time", "missing", "fixture"):
            bad = deepcopy(data)
            samples = bad["samples"]
            if mutation == "token":
                samples[-1]["proof"] = samples[-3]["proof"]
            elif mutation == "order":
                samples[-1], samples[-2] = samples[-2], samples[-1]
            elif mutation == "time":
                samples[-1]["offset_ns"] = 0
            elif mutation == "missing":
                samples.pop(2)
            elif mutation == "fixture":
                bad["fixture_sha256"] = "a" * 64
            else:
                a, b = {"backend": ("hardware", "software"), "decoder": ("software", "hardware"),
                        "viewport": ("960", "961")}[mutation]
                proof = samples[-1]["proof"]
                samples[-1]["proof"] = [line.replace(a, b) for line in proof]
            bad["receipt_sha256"] = bench.perf.receipt_digest(bad)
            with self.subTest(mutation=mutation), self.assertRaises(ValueError):
                bench.verify(bad)

    def test_requested_delay_alone_does_not_establish_detection(self):
        data = self.trial([250000, 260000, 250000, 260000, 260000, 260000, 260000, 260000])
        self.assertEqual(bench.verify(data)["status"], "not_detected")

    def test_failed_integrity_and_shorter_than_recorded_lifetime_are_rejected(self):
        data = self.trial([20000, 22000, 24000, 19000, 22000, 270000, 20000, 267000])
        data["samples"][-1]["duration_ns"] = 100
        with self.assertRaisesRegex(ValueError, "modified"):
            bench.verify(data)
        data["receipt_sha256"] = bench.perf.receipt_digest(data)
        with self.assertRaisesRegex(ValueError, "outlived"):
            bench.verify(data)

    def test_old_developer_binary_without_a_timing_marker_fails_closed(self):
        output = "\n".join(row for row in transcript("abcd1234abcd1234", 0, 9000)
                           if not row.startswith("iris-seek:"))
        bench.native.validate("windows", 0, output, "", self.root)
        with self.assertRaisesRegex(ValueError, "missing"):
            bench.read_trial("windows", "abcd1234abcd1234", 0, 0, output, "", self.root)

    def test_a_late_probe_marker_or_panicked_worker_invalidates_the_single_window_trial(self):
        nonce = "abcd1234abcd1234"
        output = "\n".join(transcript(nonce, 250, 281000))
        for diagnostics in ("iris-probe: backend linux-wayland hardware", "iris-seek: stale",
                            "thread 'decoder' panicked at cue", "iris-probe failed: late"):
            with self.subTest(diagnostics=diagnostics), self.assertRaises((ValueError, RuntimeError)):
                bench.read_trial("windows", nonce, 250, 0, output, diagnostics, self.root)
        with self.assertRaises((ValueError, RuntimeError)):
            bench.read_trial("windows", nonce, 250, 0, output + "\nthread 'ui' panicked at cue", "", self.root)

    def test_mode_changes_do_not_inherit_old_probe_or_control_settings(self):
        nonce = "abcd1234abcd1234"
        for session, stale, display in (("windows", "two-windows", None),
                                        ("linux-x11", "software", "DISPLAY"),
                                        ("linux-wayland", "seek:0123456789abcdef:750", "WAYLAND_DISPLAY")):
            inherited = {"IRIS_PROBE_OUTPUT": stale, "IRIS_CONTROL": "old",
                         "IRIS_TEST_VAULT": "old", "GPUI_HEADLESS": "1",
                         "DISPLAY": ":12", "WAYLAND_DISPLAY": "wayland-11"}
            output = "\n".join(transcript(nonce, 0, 19000)).replace("backend windows", f"backend {session}")
            result = subprocess.CompletedProcess([], 0, output, "")
            with self.subTest(session=session), patch.dict(bench.os.environ, inherited, clear=True), \
                 patch.object(bench.subprocess, "run", return_value=result) as run:
                bench.observe(self.root / "fixture", session, nonce, 0)
                env = run.call_args.kwargs["env"]
                self.assertEqual({k: v for k, v in env.items() if k.startswith("IRIS_")},
                                 {"IRIS_PROBE_OUTPUT": f"seek:{nonce}:0"})
                self.assertNotIn("GPUI_HEADLESS", env)
                self.assertEqual({"DISPLAY", "WAYLAND_DISPLAY"} & env.keys(), {display} if display else set())
                ordinary = bench.native.environment(session, self.root, env)
                self.assertNotIn("IRIS_PROBE_OUTPUT", ordinary)
                self.assertEqual(bench.os.environ["IRIS_PROBE_OUTPUT"], stale)

    def test_wrong_host_or_no_display_never_launches_the_measurement(self):
        with patch.object(bench.subprocess, "run") as run:
            for system, session in (("darwin", "windows"), ("win32", "linux-x11"), ("linux", "windows")):
                with self.subTest(system=system, session=session), patch.object(bench.sys, "platform", system), \
                     self.assertRaisesRegex(ValueError, "wrong host"):
                    bench.capture(self.root / "missing", session, 2, 200, self.root / "unused.json")
            with patch.dict(bench.os.environ, {"DISPLAY": ":11"}, clear=True), \
                 self.assertRaisesRegex(RuntimeError, "no WAYLAND_DISPLAY"):
                bench.observe(self.root / "missing", "linux-wayland", "abcd1234abcd1234", 200)
            run.assert_not_called()

    def test_timeout_retained_and_no_overwrite(self):
        data = self.trial([20000, None])
        self.assertEqual(data["samples"][-1]["failure"], "timeout")
        result = bench.verify(data)
        self.assertEqual(result["status"], "incomplete")
        self.assertEqual(result["failed"], 1)
        self.assertEqual(result["unattempted"], 6)
        with self.assertRaises(FileExistsError):
            self.trial([20000])


if __name__ == "__main__":
    unittest.main()
