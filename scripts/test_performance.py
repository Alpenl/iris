"""Offline tests for capture evidence, compatibility and observer boundaries."""

from contextlib import redirect_stderr, redirect_stdout
import copy
import io
import json
from pathlib import Path
import runpy
import subprocess
import tempfile
import time
import unittest
from unittest.mock import Mock, patch

if __package__:
    from . import performance as perf
else:
    import performance as perf

SOURCE = "1" * 40
UI = runpy.run_path(str(perf.SCRIPTS / "test-window-interactions.py"))


def runtime_sample():
    return {
        "wall_ms": 23.25, "peak_rss_bytes": 128,
        "receipt": {
            "os": "macos", "arch": "aarch64", "debug": False, "api_version": "0.0.2",
            "protocol": 2, "abi": 2, "engine": "test",
            "plugins": [{"plugin": name, "content_sha256": "a" * 64, "wasm_bytes": 512,
                         **{k: 1.5 for k in perf.PHASES}} for name in perf.PLUGINS],
        },
    }


def reseal(data):
    data["receipt_sha256"] = perf.receipt_digest(data)


class CaptureTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name)
        self.binary = self.folder / "iris"
        self.binary.write_bytes(b"fixture")
        self.version = "0.0.35"
        source = self.folder / "workload.rs"
        source.write_bytes(b"fn main() {}")
        self.enterContext(patch.object(perf, "WORKLOAD_SOURCE", source))
        self.workload = {
            "commit": SOURCE, "version": "0.0.35", "debug": False,
            "source_sha256": perf.digest(source),
            "fixture": "mixed", "added": 10000, "persisted": 10000,
            "partial_save_ms": None, "discovery_error": None,
            "samples": {k: 1.25 for k in perf.METRICS["workload"]},
        }

        def output(*cmd):
            if "show" in cmd:
                return '[workspace.package]\nversion = "0.0.35"'
            if "status" in cmd:
                return ""
            return "2" * 40 if cmd[-1].startswith("other^") else SOURCE

        def child(cmd, **kwargs):
            self.assertNotIn("IRIS_CONTROL", kwargs["env"])
            if len(cmd) > 1:
                self.assertEqual(cmd[1:], ["--version"])
                return subprocess.CompletedProcess(cmd, 0, f"Iris {self.version}\n")
            return subprocess.CompletedProcess(cmd, 0, json.dumps(self.workload))

        self.measure = Mock(side_effect=lambda *a, **kw: runtime_sample())
        for replacement in (
            patch.object(perf, "output", output), patch.object(perf, "host", return_value={"arch": "arm64"}),
            patch.object(subprocess, "run", child), patch.dict(perf.JIT, measure=self.measure),
            patch.dict(perf.os.environ, {"IRIS_CONTROL": "stale", "IRIS_SETTINGS": "real"}),
        ):
            replacement.start()
            self.addCleanup(replacement.stop)

    def capture(self, name="baseline", *extra, status=0):
        with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            code = perf.main(["capture", name, "--bin", str(self.binary), "--runs", "2",
                              "--results-dir", str(self.folder), *extra])
        self.assertEqual(code, status)
        run = perf.load(self.folder, name)
        perf.verify(run)
        return run

    def test_release_only_records_evidence_and_never_launches_ui(self):
        data = self.capture()
        self.assertEqual(data["binaries"]["runtime"]["commit_evidence"], "declared")
        self.assertEqual(data["metrics"]["iris.guides.callback_ms"]["n"], 2)
        self.assertIn("--devtools-bin", data["metrics"]["warm.tab_ms"]["reason"])
        self.assertEqual(data["metrics"]["gpu.texture_bytes"]["status"], "missing")
        profiles = [call.kwargs["env"]["IRIS_SETTINGS"] for call in self.measure.call_args_list]
        self.assertEqual(len(set(profiles)), 2)
        for path in profiles:
            self.assertNotEqual(path, "real")
            self.assertFalse(Path(path).parent.exists())
        with self.assertRaises(SystemExit):
            self.capture()
        self.assertEqual(self.measure.call_count, 2)

    def test_short_samples_with_coarse_system_ticks_keep_high_resolution_order(self):
        # Consecutive probes can fit inside one monotonic clock tick on Windows.
        with patch.object(perf.time, "monotonic_ns", return_value=10_000_000), \
             patch.object(perf.time, "perf_counter_ns", side_effect=[100, 200, 270]):
            data = self.capture()
        self.assertEqual([s["offset_ns"] for s in data["samples"]["runtime"]], [100, 170])
        data["samples"]["runtime"].reverse()
        reseal(data)
        with self.assertRaisesRegex(ValueError, "sample order"):
            perf.verify(data)

    def test_no_10k_result_for_truncated_queue(self):
        self.workload.update(persisted=2000, partial_save_ms=4.8)
        data = self.capture("old", "--workload-bin", str(self.binary))
        self.assertIn("2000/10000", data["metrics"]["queue.save_10k_ms"]["reason"])
        self.assertEqual(data["metrics"]["queue.update_10k_ms"]["status"], "missing")
        self.assertEqual(data["metrics"]["queue.save_2k_ms"]["n"], 2)
        self.assertEqual(data["samples"]["workload"][0]["partial_save_ms"], 4.8)

    def test_mixed_provenance_rejected_before_comparison(self):
        self.version = "0.0.34"
        with self.assertRaises(SystemExit):
            self.capture("v0.0.35")
        self.version = "0.0.35"
        source = self.folder / "workload.rs"
        source.write_bytes(b"fn main() {}")
        self.enterContext(patch.object(perf, "WORKLOAD_SOURCE", source))
        with self.assertRaises(SystemExit):
            self.capture("mixed", "--devtools-bin", str(self.binary), "--devtools-commit", "other")
        self.workload["commit"] = "2" * 40
        with self.assertRaises(SystemExit):
            self.capture("stale", "--workload-bin", str(self.binary))
        self.assertFalse(list(self.folder.glob("*.json")))

    def test_stale_rehashed_summaries_and_changed_build_identity_rejected(self):
        data = self.capture("old", "--workload-bin", str(self.binary))
        for field in ("n", "p50", "p95"):
            edited = copy.deepcopy(data)
            edited["metrics"]["queue.add_ms"][field] = 100
            reseal(edited)
            with self.assertRaisesRegex(ValueError, "summary"):
                perf.compare(data, edited)
        data["samples"]["workload"][1]["commit"] = "2" * 40
        reseal(data)
        with self.assertRaises(perf.IdentityMismatch):
            perf.verify(data)

    def test_probe_failure_is_partial_without_copying_stderr(self):
        self.measure.side_effect = [RuntimeError("PRIVATE"), runtime_sample()]
        data = self.capture(status=1)
        self.assertNotIn("PRIVATE", json.dumps(data))
        self.assertEqual(data["metrics"]["runtime.wall_ms"]["status"], "partial")
        self.assertNotIn("delta", perf.compare(data, data)["runtime.wall_ms"])

    def test_compare_does_not_run_binaries_or_compare_different_fixtures(self):
        before = self.capture()
        after = self.capture("candidate")
        self.binary.unlink()
        with redirect_stdout(io.StringIO()) as result:
            self.assertEqual(perf.main(["compare", "baseline", "candidate", "--json",
                                        "--results-dir", str(self.folder)]), 0)
        self.assertEqual(json.loads(result.getvalue())["runtime.wall_ms"]["delta"]["p95"], 0)
        self.assertEqual(self.measure.call_count, 4)
        for part, key, change in (("host", "arch", "other"), ("fixtures", "runtime", {"different": 1})):
            changed = copy.deepcopy(after)
            changed[part][key] = change
            reseal(changed)
            self.assertNotIn("delta", perf.compare(before, changed)["runtime.wall_ms"])


class ProbeTest(unittest.TestCase):
    def test_last_window_reports_case_and_windows_status_without_process_details(self):
        session = Mock()
        session.wait_for.return_value = (0, "[iris/control] close-window ok")
        session.proc.wait.return_value = 0
        UI["close_last_window"](session, "workbench/windows")
        session.send.assert_called_once_with("close-window")
        session.proc.wait.assert_called_once_with(timeout=12)
        for code in (0xC0000005, -1073741819):
            session.proc.wait.return_value = code
            with self.assertRaises(AssertionError) as failure:
                UI["close_last_window"](session, "recovery/explicit")
            self.assertEqual(str(failure.exception),
                             f"recovery/explicit shutdown failed: exit code {code} (0xC0000005)")

    def test_last_window_shortcut_and_timeout_preserve_the_case(self):
        session = Mock()
        session.proc.wait.side_effect = subprocess.TimeoutExpired("private path", 8)
        with self.assertRaisesRegex(AssertionError, "^inline-focus shutdown timed out after 8s$"):
            UI["close_last_window"](session, "inline-focus", timeout=8, shortcut="cmd-w")
        session.send_key.assert_called_once_with("cmd-w")
        session.send.assert_not_called()
        session.proc.wait.assert_called_once_with(timeout=8)

    def test_startup_profiles_request_a_fixed_window_and_still_reject_observed_drift(self):
        with perf.ui_profile() as cold:
            settings = Path(cold.name) / "settings.conf"
            options = dict(line.split(" = ") for line in settings.read_text(encoding="utf-8").splitlines())
            self.assertEqual((options["window_width"], options["window_height"]), ("1200", "660"))
            self.assertEqual(options["auto_update"], "off")
        data = {"fixtures": {}}
        perf.fixture(data, "cold", {"window": {"w": 1200, "h": 660}, "sidebar": [False]})
        with self.assertRaisesRegex(perf.IdentityMismatch, "cold fixture changed"):
            perf.fixture(data, "cold", {"window": {"w": 1180, "h": 660}, "sidebar": [False]})

    def test_posix_cpu_time_is_cumulative_and_no_sample_stays_missing(self):
        parse = perf.JIT["parse_ps_sample"]
        self.assertEqual(parse("  2048  0:03.20\n"), (2097152, 2097152, 3.2))
        self.assertEqual(parse("20 1-01:02:03")[2], 90123)
        self.assertEqual(parse("20 -")[2], None)
        self.assertEqual(parse("20 0:00.00"), (20480, 20480, 0.0))
        self.assertEqual(parse("0 0:00.00"), (None, None, None))
        self.assertEqual(parse(""), (None, None, None))

    def test_visible_frames_require_a_new_matching_color_and_the_right_file(self):
        movie = Path("colors.mp4")
        session = Mock()
        session.get_prop.return_value = str(movie)
        red, blue = bytes((231, 56, 21)), bytes((10, 32, 250))
        with patch.object(subprocess, "check_output", side_effect=[b"\0\0\0", b"\0\0\0", red, red, blue]):
            row = {"values": {}}
            perf.visible_frames(session, movie, row)
        for action, color in (("open", "red"), ("seek", "blue")):
            self.assertEqual(row[action]["color"], color)
            self.assertEqual(row[action]["snapshots"], 2)
            self.assertEqual(row["values"][f"video.{action}_visible_upper_ms"], row[action]["elapsed_ns"] / 1e6)
        with patch.object(subprocess, "check_output", return_value=red), self.assertRaisesRegex(ValueError, "ambiguous"):
            perf.visible_frames(session, movie, {"values": {}})
        session.get_prop.return_value = "other.mp4"
        with patch.object(subprocess, "check_output", side_effect=[blue, red]), self.assertRaisesRegex(ValueError, "active"):
            perf.visible_frames(session, movie, {"values": {}})

    def test_median_nearest_rank_and_strict_frame_budgets(self):
        sample = perf.summarize(list(range(1, 21)))
        self.assertEqual((sample["p50"], sample["p95"]), (10.5, 19))
        frames = perf.summarize([8.333, 8.334, 16.666, 16.667, 80], intervals=True)
        self.assertEqual(frames["over_budget"], {"60Hz": 2, "120Hz": 4})
        for invalid in (True, -1, float("nan"), float("inf"), "5"):
            with self.assertRaises(ValueError):
                perf.summarize([invalid])

    def test_startup_needs_a_render_after_the_tab_change(self):
        session = Mock(launch_started_ns=time.perf_counter_ns())
        session.query_ui_json.side_effect = [
            {"renders": 2, "window": {}, "directory_open": False},
            {"renders": 2, "directory_open": True}, {"renders": 3, "directory_open": True},
            {"directory_open": False}, {"installed_plugins": list(perf.PLUGINS)},
        ]
        row = {"values": {}}
        UI["perf_startup"](session, "cold", row)
        self.assertEqual(row["renders"], [2, 3])
        self.assertGreaterEqual(row["values"]["cold.first_interaction_ms"], row["values"]["cold.first_ui_ms"])

    def test_start_render_probe_requires_perf_start_ack(self):
        session = Mock()
        session.wait_for.return_value = (0.0, "[iris/control] perf-start ok")
        UI["start_render_probe"](session)
        session.wait_for.side_effect = RuntimeError("Iris binary rejected control command: unknown command: perf-start")
        with self.assertRaises(RuntimeError):
            UI["start_render_probe"](session)

    def test_media_without_audio_or_wrong_frame_count_is_rejected(self):
        video = {"codec_type": "video", "codec_name": "h264", "width": 640, "height": 360,
                 "avg_frame_rate": "30/1", "nb_frames": "360", "duration": "12.000000"}
        audio = {"codec_type": "audio", "codec_name": "aac", "sample_rate": "48000",
                 "channels": 2, "duration": "12.000000"}
        perf.verify_streams([video, audio])
        for invalid in ([video], [dict(video, nb_frames="359"), audio], [video, dict(audio, codec_name="mp3")]):
            with self.assertRaises(ValueError):
                perf.verify_streams(invalid)


if __name__ == "__main__":
    unittest.main()
