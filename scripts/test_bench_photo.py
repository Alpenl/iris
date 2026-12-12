"""Offline photo benchmark regressions. No GUI, network, encoder, or Rust build."""

from contextlib import redirect_stdout, redirect_stderr
import copy
import io
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch, Mock

if __package__:
    from . import bench_photo as bench
else:
    import bench_photo as bench


class Workload(unittest.TestCase):
    def test_full_burst_direction_changes_and_equal_size_control(self):
        cards = bench.cards("jpg", False)
        self.assertEqual(len(set(c["layout"] for c in cards)), 20)
        self.assertEqual([c["width"] for c in cards[:3]], [8064, 8064, 8060])
        for smoke, keys, targets in [(True, 9, [3, 0, 1]), (False, 74, [10, 0, 7, 0, 2, 4, 6, 8])]:
            schedule = list(bench.schedule(smoke))
            self.assertEqual([s[3] for s in schedule[:3]], [0, 1, 0])
            self.assertEqual(sum(len(s[1]) for s in schedule[3:]), keys)
            self.assertEqual([s[3] for s in schedule[3:]], targets)
            self.assertEqual(set(schedule[-1][1]), {"L", "R"})

    def test_directory_control_varies_listing_size_without_changing_the_inputs(self):
        cards = bench.cards("jpg", False, 20)
        self.assertEqual(cards, bench.cards("jpg", False, 8192))
        self.assertEqual([(c["width"], c["height"]) for c in cards[:2]], [(640, 480)] * 2)
        self.assertEqual(len({c["layout"] for c in cards}), 20)
        steps = list(bench.schedule(False, 8192))
        self.assertEqual(steps, list(bench.schedule(False, 20)))
        self.assertEqual(steps[1:11], [("burst", "R" * 10, 45, 10), ("burst", "L" * 10, 45, 0)] * 5)
        self.assertEqual(steps[11:], [("single", "R", 0, 1), ("single", "L", 0, 0)] * 20)
        for smoke, size in ((True, 20), (False, 21), (False, True), (False, 20.0)):
            with self.assertRaisesRegex(ValueError, "directory workload"):
                bench.cards("jpg", smoke, size)

    def test_directory_aliases_must_remain_links_to_the_original_cards(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory())) / "directory"
        with patch.object(bench, "DIRECTORY_SIZES", (20, 24)), patch.object(
                bench, "encode_card", side_effect=lambda p, c: p.write_text(c["layout"])):
            folder, manifest = bench.album(root, "jpg", False, directory_size=24)
            self.assertEqual(len(list(folder.iterdir())), 24)
            alias = folder / "photo-00020.jpg"
            self.assertTrue(alias.samefile(folder / manifest[0]["file"]))
            alias.unlink()
            alias.write_text(manifest[0]["layout"])
            with self.assertRaisesRegex(ValueError, "fixture link"):
                bench.album(root, "jpg", False, create=False, directory_size=24)

    def test_backend_override_and_platform_default_ignore_inherited_flags(self):
        profile = tempfile.TemporaryDirectory()
        self.enterContext(profile)
        with patch.dict(os.environ, {"IRIS_NATIVE_PHOTOS": "stale"}), patch.object(
                bench.subprocess, "Popen", side_effect=RuntimeError("probe")) as popen:
            for reusable in (profile, None):
                for enabled, expected in ((False, "0"), (True, "1"), (None, None)):
                    with self.assertRaisesRegex(RuntimeError, "probe"):
                        bench.UI["IrisHarnessSession"](Path("iris"), profile=reusable, native_photos=enabled)
                    env = popen.call_args.kwargs["env"]
                    self.assertEqual(env.get("IRIS_NATIVE_PHOTOS"), expected)
                    self.assertEqual(os.environ["IRIS_NATIVE_PHOTOS"], "stale")

    def test_windows_requires_explicit_on_screen_capture_before_launch(self):
        with patch.object(bench, "os", Mock(name="Windows")) as windows, patch.object(bench, "capture") as capture:
            windows.name = "nt"
            with redirect_stderr(io.StringIO()) as err, self.assertRaises(SystemExit):
                bench.main(["bench", "--smoke"])
            self.assertIn("--allow-desktop-capture", err.getvalue())
            capture.assert_not_called()

    def test_native_snapshot_decoder_rejects_truncated_pixels(self):
        with patch.object(bench.subprocess, "check_output", return_value=b"P6\n2 1\n255\nABCDEF") as read:
            self.assertEqual(bench.decode_snapshot("frame.png").rgb, b"ABCDEF")
            read.return_value = b"P6\n2 1\n255\nABC"
            with self.assertRaisesRegex(ValueError, "conversion"):
                bench.decode_snapshot("frame.png")

    def test_fixture_bytes_reused_and_change_rejected(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory())) / "jpg"
        with patch.object(bench, "encode_card", side_effect=lambda p, c: p.write_text(c["layout"])) as encoder:
            folder, manifest = bench.album(root, "jpg", True)
            self.assertEqual(bench.album(root, "jpg", True), (folder, manifest))
            (folder / manifest[2]["file"]).write_text("changed")
            with self.assertRaisesRegex(ValueError, "changed photo fixtures"):
                bench.album(root, "jpg", True)
            self.assertEqual(encoder.call_count, 4)


class Clock:
    def __init__(self):
        self.now = 0

    def perf_counter(self):
        self.now += 0.001
        return self.now

    def sleep(self, duration):
        self.now += duration


class FakeWindow:
    """Script the private devtools stream and one stale frame per transition."""
    def __init__(self, binary, *, profile, timeout, native_photos, fault=None, directory_size=None):
        self.private_dir = Path(profile.name)
        self.queue = []
        self.fault = fault
        self.native = native_photos
        self.timeout = timeout
        self.path_timeouts = []
        self.top = fault == "already_pinned"
        self.pin_keys = []
        self.toast = False
        self.toast_cleared = True
        self.visibility_checks = 0
        self.cards = bench.cards("jpg", directory_size is None, directory_size)
        self.count = directory_size or len(self.cards)
        self.height = self.cards[0]["height"]
        self.current = 0
        self.frames = 0
        self.probes = 0
        self.pending = False
        self.closed = False
        self.snap_when = []
        self.inputs = []

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.closed = True

    def resize(self, w, h, **kwargs):
        return {"window": {"w": w, "h": h}}

    def query_ui_line(self):
        top = "" if self.fault == "missing_top" else f" top={str(self.top).lower()}"
        toast = "Some(pin)" if self.toast else "None"
        self.toast_cleared = not self.toast
        self.toast = False
        return f"{top} rows={self.count + 1} queue=0 toast={toast}"

    def send_key(self, key):
        self.pin_keys.append(key)
        if key != "t" or hasattr(self, "folder"):
            raise AssertionError("unexpected setup key")
        if self.fault != "pin_failed":
            self.top = not self.top
        self.toast = self.fault == "toast"
        self.toast_cleared = not self.toast
        return True

    def send(self, command):
        if command.startswith("open "):
            if not self.toast_cleared:
                raise AssertionError("opening before setup toast cleared")
            self.folder = Path(command[5:]).parent
            self.pending = True
            return
        if command.startswith("key "):
            self.inputs.append((command, len(self.queue)))
            self.current += 1 if command == "key right" else -1
            self.frames = self.probes = 0
            self.pending = True
            line = command + (" handled=false" if self.fault == "key" else " handled=true")
        elif command == "interaction":
            self.probes += 1
            self.pending = self.probes < 3
            state = {"media_ready": not self.pending}
            if self.fault != "legacy":
                state.update(photo_target_index=0 if self.fault == "wrong_target" else self.current,
                             photo_ready_index=None if self.pending else self.current, photo_cache_hits=2)
            if self.native and self.fault != "legacy":
                w = self.cards[self.current]["width"]
                state.update(photo_native=self.fault != "fallback", photo_upgrading=self.probes < 4,
                             photo_stage="fallback" if self.fault == "fallback" else "fit",
                             photo_source_size=[w, self.height], photo_output_size=[w // 2, self.height // 2],
                             photo_committed_index=self.current)
            line = "interaction " + json.dumps(state)
        elif command == "window-visibility":
            line = "window-visibility " + ("occluded" if self.fault == "stale" else "private control detail")
        elif command.startswith("photo-path-matches "):
            self.path_timeouts.append(self.timeout)
            expected = self.folder / self.cards[self.current]["file"]
            line = "photo-path-matches " + str(self.fault != "path" and command.endswith(str(expected))).lower()
        elif command == "state":
            width = self.cards[self.current]["width"]
            line = (f"state video=({width}, {self.height}) video_rect=Some([0, 0, 120, 90]) "
                    f"dock=None renders={self.probes} win=(120,90)")
            self.visibility_checks += 1
            hidden = ((self.fault == "initially_hidden" and self.visibility_checks == 1)
                      or (self.fault == "window_lost" and hasattr(self, "folder")))
            if self.fault != "old_window":
                line += " visibility=" + ("occluded" if hidden else "visible")
        else:
            line = command + " ok"
        self.queue.append((bench.time.perf_counter(), bench.PREFIX + line))

    def wait_for(self, prefixes, timeout=None):
        return self.queue.pop(0)

    def snap(self, path):
        self.snap_when.append(self.pending)
        self.frames += 1
        index = self.current
        stale = self.fault in ("stale", "stale_no_path")
        if self.frames == 1 or stale:
            index = (self.current + 1) % len(self.cards)
        path.write_text(self.cards[index]["layout"])
        if stale:
            bench.time.sleep(10)
        return True

    def get_prop(self, prop):
        if self.native and self.fault not in ("fallback", "legacy"):
            raise AssertionError("native photo has no mpv entry")
        if self.frames < 2 or self.pending:
            raise AssertionError("mpv queried before ready and correct pixels")
        if prop == "path":
            self.path_timeouts.append(self.timeout)
            if self.fault == "stale_no_path":
                raise RuntimeError("private control detail")
            return str(self.folder / self.cards[1 if self.fault == "path" else self.current]["file"])
        if prop.endswith("w"):
            return "1" if self.fault == "width" else str(self.cards[self.current]["width"])
        return str(self.height)


def frame(path):
    swatches = [bytes(bench.frames.SWATCHES[k]) for k in path.read_text()]
    pixels = b"".join((swatches[i] * 60 + swatches[i + 1] * 60) * 45 for i in (0, 2))
    return bench.UI["ui"]["ImageBuffer"](120, 90, pixels)


class Receipts(unittest.TestCase):
    def setUp(self):
        self.folder = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.binary = self.folder / "iris"
        self.binary.write_bytes(b"devtools")
        self.windows = []
        self.directory_size = None
        self.fault = None
        self.out = self.enterContext(redirect_stdout(io.StringIO()))
        self.enterContext(redirect_stderr(io.StringIO()))

        def session(*args, **kwargs):
            self.windows.append(FakeWindow(*args, **kwargs, fault=self.fault, directory_size=self.directory_size))
            return self.windows[-1]

        for mock in (
                patch.object(bench, "time", Clock()), patch.object(bench.sys, "platform", "darwin"),
                patch.object(bench.shutil, "which", return_value=str(self.binary)),
                patch.object(bench, "memory", return_value=123),
                patch.object(bench.perf, "output", return_value=""),
                patch.object(bench.perf, "commit", return_value="1" * 40),
                patch.object(bench.perf, "version_at", return_value="0.0.35"),
                patch.object(bench.perf, "host", return_value={"arch": "arm64"}),
                patch.object(bench.perf, "binary_identity", return_value={
                    "version": "0.0.35", "arch": "arm64", "build": "debug",
                    "source_commit": "1" * 40, "sha256": bench.perf.digest(self.binary)}),
                patch.object(bench, "encode_card", side_effect=lambda path, card: path.write_text(card["layout"])),
                patch.object(bench, "decode_snapshot", frame), patch.dict(bench.UI, IrisHarnessSession=session)):
            self.enterContext(mock)

    def capture(self, label, *, failed=False, native=False):
        workload = ["--directory-size", str(self.directory_size)] if self.directory_size else ["--smoke"]
        status = bench.main(["bench", label, "--bin", str(self.binary), "--results-dir", str(self.folder),
                             *workload, "--allow-desktop-capture", *(["--native"] if native else [])])
        self.assertEqual(status, 1 if failed else 0)
        self.assertTrue((self.folder / f"{label}.md").is_file())
        return json.loads((self.folder / f"{label}.json").read_text(encoding="utf-8"))

    def test_directory_receipts_recheck_the_catalog_and_reject_cross_size_deltas(self):
        with patch.object(bench, "DIRECTORY_SIZES", (20, 24)):
            self.directory_size = 20
            small = self.capture("small")
            self.directory_size = 24
            large = self.capture("large")
            self.assertEqual([s["catalog_rows"] for s in large["samples"]], [25, 25])
            self.assertEqual(small["fixtures"], large["fixtures"])
            metric = bench.compare(small, large)["metrics"]["jpg.burst.ack_ms"]
            self.assertEqual(metric["reason"], "different photo workload")
            self.assertNotIn("delta", metric)
            for rows in (21, 25.0, None):
                large["samples"][0]["catalog_rows"] = rows
                large["receipt_sha256"] = bench.perf.receipt_digest(large)
                with self.assertRaisesRegex(ValueError, "directory row count"):
                    bench.verify(large)

    def test_raw_capture_separates_response_from_visible_upper_and_never_blocks_between_keys(self):
        data = self.capture("before")
        bench.verify(data)
        response, presentation = self.windows
        self.assertTrue(response.closed and presentation.closed)
        self.assertFalse(any(response.snap_when))
        self.assertTrue(any(presentation.snap_when))
        self.assertEqual(response.inputs[2:5], [("key right", 0), ("key right", 2), ("key right", 4)])
        self.assertEqual(data["metrics"]["jpg.burst.ack_ms"]["n"], 9)
        self.assertEqual(data["metrics"]["jpg.burst.target_ms"]["n"], 9)
        self.assertEqual(data["metrics"]["jpg.photo_cache_hits"]["p50"], 2)
        self.assertEqual(data["metrics"]["jpg.burst.frames_before_match"]["p50"], 1)
        rows = data["samples"][1]["rows"]
        self.assertEqual(data["metrics"]["jpg.open.visible_upper_ms"]["p50"], rows[0]["frames"][1]["finish_ms"])
        self.assertNotIn(str(self.folder), json.dumps(data))
        with self.assertRaises(SystemExit):
            self.capture("before")
        self.assertEqual(len(self.windows), 2)

    def test_each_process_checks_pinning_before_open_without_toggling_it_off(self):
        for fault, pinned in (("toast", False), ("already_pinned", True)):
            self.fault = fault
            data = self.capture(fault)
            self.assertEqual(data["window_policy"], "focus-and-pin")
            for sample, window in zip(data["samples"], self.windows[-2:], strict=True):
                self.assertEqual(window.pin_keys, [] if pinned else ["t"])
                self.assertIs(sample["top_before"], pinned)
                self.assertIs(sample["top_at_start"], True)
                self.assertTrue(all(t == bench.TIMEOUT for t in window.path_timeouts))

    def test_visibility_must_hold_from_setup_through_each_sample(self):
        self.fault = "initially_hidden"
        before = self.capture("visible")
        for sample in before["samples"]:
            self.assertEqual(sample["visibility_at_start"], "visible")
        damaged = copy.deepcopy(before)
        damaged["samples"][0]["rows"][0]["checks"][0]["visibility"] = "hidden"
        damaged["receipt_sha256"] = bench.perf.receipt_digest(damaged)
        with self.assertRaisesRegex(ValueError, "visibility"):
            bench.verify(damaged)
        self.fault = "old_window"
        old = self.capture("old")
        self.assertEqual(bench.compare(old, before)["reason"], "different window visibility policy")
        self.fault = "window_lost"
        lost = self.capture("interrupted", failed=True)
        for sample in lost["samples"]:
            row, = sample["rows"]
            self.assertEqual(row["checks"][-1]["visibility"], "occluded")
            self.assertFalse(row["frames"])
        self.assertEqual(bench.compare(before, lost)["reason"], "incomplete capture")

    def test_unconfirmed_pin_fails_before_any_media_input(self):
        for fault in ("missing_top", "pin_failed"):
            self.fault = fault
            data = self.capture(fault, failed=True)
            self.assertFalse(data["metrics"])
            self.assertEqual(len(bench.failures(data)), 2)
            for sample, window in zip(data["samples"], self.windows[-2:], strict=True):
                self.assertFalse(sample["rows"])
                self.assertFalse(hasattr(window, "folder"))
                self.assertEqual(window.pin_keys, [] if fault == "missing_top" else ["t"])

    def test_failed_pixel_check_records_bounded_diagnostic_only_and_preserves_timeout(self):
        for native, fault in ((False, "stale"), (True, "stale"), (False, "stale_no_path")):
            self.fault = fault
            label = f"{fault}-{native}"
            data = self.capture(label, native=native, failed=True)
            self.assertNotIn("private control detail", json.dumps(data))
            self.assertNotIn(str(self.folder), json.dumps(data))
            self.assertFalse(data["metrics"])
            for sample, window in zip(data["samples"], self.windows[-2:], strict=True):
                self.assertEqual(sample["error"], "TimeoutError at step 1")
                row, = sample["rows"]
                self.assertNotIn("path_match", row)
                self.assertNotIn("path_ms", row)
                self.assertEqual(row["visibility_after_failure"], "occluded" if fault == "stale" else None)
                self.assertIs(row["path_match_after_failure"], True if fault == "stale" else None)
                self.assertEqual(window.path_timeouts, [1.0])
                self.assertEqual(window.timeout, bench.TIMEOUT)
            report = (self.folder / f"{label}.md").read_text(encoding="utf-8")
            self.assertIn("video=[1200, 900]", report)
            self.assertIn(f"renders(first ready → last)=3 → {8 if native else 7}", report)
            self.assertIn("renders(first ready → last)=3 → 5", report)
            self.assertIn("captures=5, size=[120, 90] → [120, 90]", report)

    def test_snapshot_backend_is_bound_to_receipts_and_comparisons(self):
        old = self.capture("legacy")
        updated = copy.deepcopy(old)
        for sample in updated["samples"]:
            sample["capture"] = "own-window-sck"
        bench.record_capture(updated)
        self.assertEqual(updated["capture"], "own-window-sck")
        updated["receipt_sha256"] = bench.perf.receipt_digest(updated)
        result = bench.compare(old, updated)
        self.assertEqual(result["reason"], "different host or capture mechanism")
        self.assertFalse(any("delta" in metric for metric in result["metrics"].values()))
        updated["samples"][0]["capture"] = "own-window"
        updated["receipt_sha256"] = bench.perf.receipt_digest(updated)
        with self.assertRaisesRegex(ValueError, "snapshot backend"):
            bench.verify(updated)

    def test_legacy_receipts_remain_comparable_only_with_the_same_window_policy(self):
        current = self.capture("current")
        old = copy.deepcopy(current)
        del old["window_policy"]
        for sample in old["samples"]:
            del sample["top_before"], sample["top_at_start"]
        old["harness"]["sha256"]["bench_photo.py"] = "0" * 64
        old["receipt_sha256"] = bench.perf.receipt_digest(old)
        self.assertIn("delta", bench.compare(old, old)["metrics"]["jpg.burst.ack_ms"])
        result = bench.compare(old, current)
        self.assertEqual(result["window_policy"], ["focus-only", "focus-and-pin"])
        self.assertEqual(result["reason"], "different window visibility policy")
        self.assertFalse(any("delta" in pair for pair in result["metrics"].values()))
        self.assertIn("focus-only", bench.markdown(old, current))
        for key in ("top_before", "top_at_start"):
            broken = copy.deepcopy(current)
            del broken["samples"][0][key]
            broken["receipt_sha256"] = bench.perf.receipt_digest(broken)
            with self.assertRaisesRegex(ValueError, "window pin evidence"):
                bench.verify(broken)

    def test_legacy_has_no_fabricated_target_or_cache_result(self):
        self.fault = "legacy"
        data = self.capture("legacy")
        for key in ("jpg.photo_cache_hits", "jpg.photo_cancelled", "jpg.burst.target_ms"):
            self.assertIn("missing", data["metrics"][key])
        self.assertIn("p90", data["metrics"]["jpg.burst.ready_ms"])

    def test_waits_for_native_upgrade_and_never_labels_a_fit_frame_full_resolution(self):
        before = self.capture("before")
        after = self.capture("native", native=True)
        self.assertTrue(after["native"])
        self.assertTrue(all(window.native for window in self.windows[2:]))
        result = bench.compare(before, after)
        self.assertIn("jpg fit 1200×900 → 600×450", result["outputs"][1])
        self.assertIn("delta", result["metrics"]["jpg.burst.ack_ms"])
        self.assertNotIn("delta", result["metrics"]["jpg.burst.full_geometry_ms"])
        self.assertLess(after["metrics"]["jpg.open.ready_ms"]["p50"], after["metrics"]["jpg.open.settled_ms"]["p50"])
        self.fault = "fallback"
        fallback = self.capture("fallback", native=True)
        self.assertIn("jpg fallback 1200×900 → 1200×900", bench.quality(fallback))
        for fault in ("legacy", "path"):
            self.fault = fault
            self.capture(f"native-{fault}", native=True, failed=True)

    def test_no_hidden_retry_or_partial_delta_on_failure(self):
        before = self.capture("before")
        for fault in ("stale", "path", "key", "width", "wrong_target"):
            with self.subTest(fault=fault):
                self.fault = fault
                after = self.capture(fault, failed=True)
                self.assertEqual(len(bench.failures(after)), 2)
                self.assertEqual(len(after["samples"][0]["rows"][0]["frames"]), 5 if fault == "stale" else 2)
                self.assertEqual(bench.compare(before, after)["reason"], "incomplete capture")
        self.assertEqual(len(self.windows), 12)

    def test_offline_comparison_validates_raw_frame_path_summary_and_comparability(self):
        before = self.capture("before")
        after = self.capture("after")
        self.binary.unlink()
        self.out.seek(0)
        self.out.truncate()
        self.assertEqual(bench.main(["compare", "before", "after", "--results-dir", str(self.folder), "--json"]), 0)
        comparison = json.loads(self.out.getvalue())
        self.assertEqual(comparison["metrics"]["jpg.burst.ack_ms"]["delta"]["p90"], 0)
        self.assertEqual(comparison["metrics"]["jpg.open.ready_ms"]["reason"], "single observation")
        edited = copy.deepcopy(after)
        row = edited["samples"][0]["rows"][1]
        row["frames"][-1]["rgb"] = row["frames"][0]["rgb"]
        edited["receipt_sha256"] = bench.perf.receipt_digest(edited)
        with self.assertRaisesRegex(ValueError, "frame"):
            bench.verify(edited)
        for edit in ("path", "summary", "host", "fixture", "binary", "window"):
            changed = copy.deepcopy(after)
            if edit == "path":
                changed["samples"][0]["rows"][0]["path_match"] = False
            if edit == "summary":
                changed["metrics"]["jpg.burst.ack_ms"]["n"] = 100
            if edit == "host":
                changed["host"]["arch"] = "other"
            if edit == "fixture":
                changed["fixtures"]["jpg"][0]["sha256"] = "0" * 64
            if edit == "binary":
                changed["binary"]["source_commit"] = "2" * 40
            if edit == "window":
                changed["samples"][1]["window"]["w"] += 1
            changed["receipt_sha256"] = bench.perf.receipt_digest(changed)
            if edit in ("host", "fixture", "window"):
                self.assertNotIn("delta", bench.compare(before, changed)["metrics"]["jpg.burst.ack_ms"])
            else:
                with self.assertRaises(ValueError):
                    bench.compare(before, changed)


if __name__ == "__main__":
    unittest.main()
