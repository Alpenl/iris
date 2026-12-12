"""Headless regression checks for photo-harness.py and icc-report.py."""
import json
from pathlib import Path
import runpy
import sys
import tempfile
import unittest
from unittest.mock import Mock, call, patch

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
import photo_frames as frames  # noqa: E402

CODEC = runpy.run_path(str(SCRIPTS / "plugin-ui-harness.py"))
REPORT = runpy.run_path(str(SCRIPTS / "icc-report.py"))
ImageBuffer = CODEC["ImageBuffer"]


class OrientationTests(unittest.TestCase):
    def test_cancelling_a_mirror_and_rotating_keeps_all_four_corners(self):
        for tag, flip, cancelled, rotated in [
            (2, "h", "RGBY", "BRYG"), (4, "shift-h", "RGBY", "BRYG"),
            (5, "h", "BRYG", "YBGR"), (7, "h", "GYRB", "RGBY"),
        ]:
            with self.subTest(tag=tag):
                opened, flipped, turned = frames.transform_steps(tag)
                self.assertEqual(flipped[:2], (flip, cancelled))
                self.assertEqual(turned[:2], ("r", rotated))
                self.assertEqual(turned[2], (opened[2] + 90) % 360)

    def test_single_corner_is_not_enough_and_stale_frames_are_distinguishable(self):
        previous = None
        for tag in range(1, 9):
            for _, layout, _ in frames.transform_steps(tag):
                colors = {k: frames.SWATCHES[c] for k, c in zip((0, 90, 270, 180), layout, strict=True)}
                self.assertTrue(frames.layout_matches(colors, layout))
                if previous:
                    self.assertFalse(frames.layout_matches(previous, layout))
                previous = colors
                # Swapping just the two off-diagonal corners leaves the top left unchanged.
                wrong = {**colors, 90: colors[270], 270: colors[90]}
                self.assertFalse(frames.layout_matches(wrong, layout))

    def test_ambiguous_red_and_yellow_corners_cannot_prove_either_orientation(self):
        orange = (237, 126, 40)
        colors = {0: orange, 90: frames.SWATCHES["G"], 270: frames.SWATCHES["B"], 180: orange}
        for layout in ("RGBY", "YGBR"):
            self.assertFalse(frames.layout_matches(colors, layout))


class HugeTests(unittest.TestCase):
    # A 400x400 view at 2x, with chrome and side pane outside the picture.
    rect = (30, 12, 200, 200)
    sizes = {(20000, 3000): (400, 60, 10), (4000, 40000): (40, 400, 5),
             (12000, 12000): (400, 400, 400 / 24)}

    def frame(self, size, *, grid=True, marker=True, gray=True):
        width, height, step = self.sizes[size]
        x0, y0 = 260 - width // 2, 224 - height // 2
        pixels = bytearray(480 * 440 * 3)
        for y in range(height):
            for x in range(width):
                rgb = (52, 58, 65) if gray else (0, 0, 0)
                if grid and min(x % step, y % step) < 1:
                    rgb = (95, 65, 62)
                if marker and x >= width - 2 * step and y >= height - 2 * step:
                    rgb = (233, 51, 35)
                start = ((y0 + y) * 480 + x0 + x) * 3
                pixels[start:start + 3] = bytes(rgb)
        return ImageBuffer(480, 440, bytes(pixels))

    def matches(self, image, size):
        return frames.huge_matches(frames.huge_samples(image, self.rect, 240, size))

    def test_fit_excludes_letterbox_and_distinguishes_each_previous_frame(self):
        for size in self.sizes:
            image = self.frame(size)
            self.assertEqual([other for other in self.sizes if self.matches(image, other)], [size])

    def test_black_missing_grid_missing_marker_and_missing_background(self):
        size = (20000, 3000)
        self.assertFalse(self.matches(ImageBuffer(480, 440, bytes(480 * 440 * 3)), size))
        for key in ("grid", "marker", "gray"):
            with self.subTest(key):
                self.assertFalse(self.matches(self.frame(size, **{key: False}), size))


class SwatchTests(unittest.TestCase):
    def setUp(self):
        self.temp = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.folder = self.temp / "icc"
        self.folder.mkdir()

    def fixtures(self, names):
        for name in names:
            (self.folder / name).touch()
        return list(frames.icc_fixtures(self.folder, self.temp, CODEC["encode_rgb_png"]))

    def test_order_prevents_stale_frame_even_when_profiles_look_identical(self):
        colors = {"red": (231, 51, 35), "green": (117, 251, 76), "blue": (0, 0, 248), "orange": (186, 123, 71)}
        names = [f"{color}-{profile}.png" for color in colors for profile in ("p3", "srgb", "adobergb", "untagged")]
        names.append("red-p3-jpeg.jpg")
        self.assertEqual(len(self.fixtures(names)), 17)
        names.extend(f"{color}-{profile}-webp.webp" for color in ("red", "green", "orange")
                     for profile in ("p3", "srgb", "adobergb"))
        paths = self.fixtures([*names, "p3.icc"])
        self.assertCountEqual([p.name for p in paths], names)
        previous = dict.fromkeys([0, 90, 180, 270, "center"], (0, 0, 0))
        for path in paths:
            rgb = colors[path.name.partition("-")[0]]
            image = ImageBuffer(60, 40, bytes(rgb) * 2400)
            sample = frames.icc_samples(image, (0, 0, 30, 20), 30)
            self.assertTrue(frames.icc_matches(sample, path.name))
            self.assertFalse(frames.icc_matches(previous, path.name))
            self.assertFalse(frames.icc_matches(dict(sample, center=(0, 0, 0)), path.name))
            self.assertFalse(frames.icc_matches({"center": rgb}, path.name))
            previous = sample

    def test_absent_or_unrecognized_fixture_is_an_error(self):
        with self.assertRaisesRegex(RuntimeError, "No ICC"):
            self.fixtures(["p3.icc"])
        with self.assertRaisesRegex(RuntimeError, "Unknown ICC"):
            self.fixtures(["unrecognized.png"])

    def test_one_hue_subset_uses_a_contrasting_private_frame(self):
        first, guard, last = self.fixtures(["red-p3.png", "red-srgb.png"])
        self.assertEqual((first.parent, guard.parent, last.parent), (self.folder, self.temp, self.folder))
        image = CODEC["decode_png"](guard.read_bytes())
        sample = frames.icc_samples(image, (0, 0, 600, 400), 600)
        self.assertTrue(frames.icc_matches(sample, guard.name))
        self.assertFalse(frames.icc_matches(sample, last.name))

    def test_report_checks_both_files_but_reads_old_results(self):
        source, snap = self.temp / "red-p3.png", self.temp / "snap.png"
        source.write_bytes(b"source")
        snap.write_bytes(b"frame")
        result = frames.icc_hashes(source, snap)
        verify = REPORT["verify_inputs"]
        verify({}, source, snap)
        verify(result, source, snap)
        for file, key in [(source, "source_sha256"), (snap, "snap_sha256")]:
            original = file.read_bytes()
            file.write_bytes(b"replacement")
            with self.assertRaisesRegex(RuntimeError, key):
                verify(result, source, snap)
            file.write_bytes(original)

    def test_failed_icc_capture_invalidates_only_the_previous_icc_run(self):
        path = self.temp / "results.json"
        good = {"red-p3.png": {"rect": [0, 0, 600, 400]}}
        path.write_text(json.dumps({"icc": good}) + '\n{"huge": {}}\n', encoding="utf-8")
        self.assertEqual(REPORT["latest_results"](path), good)
        with path.open("a", encoding="utf-8") as result:
            result.write('{"icc": null}\n')
        self.assertIsNone(REPORT["latest_results"](path))


class FlipTests(unittest.TestCase):
    def setUp(self):
        self.folder = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.files = [self.folder / f"flip-{i:02d}-w{8064 - 2 * i}.jpg" for i in range(20)]
        for file in self.files:
            file.touch()
        self.iris = Mock(mpv_msgs=[])
        self.iris.open_and_wait.return_value = 0.2
        self.enterContext(patch.object(frames.time, "sleep"))

    def test_new_path_with_previous_width_and_correct_width_on_wrong_path_are_insufficient(self):
        self.enterContext(patch.object(frames.time, "perf_counter", return_value=0.0))
        self.iris.get.side_effect = [(self.files[0], 0.1), (self.files[1], 0.2), ("8064", 0.3),
                                     (self.files[1], 0.4), ("8062", 0.5)]
        self.assertEqual(frames.wait_for_photo(self.iris, self.files[1], 0, 30, 8062), 0.5)
        self.assertEqual(self.iris.get.call_args_list, [
            call("path"), call("path"), call("video-params/w"), call("path"), call("video-params/w")])

    def test_complete_sequence_and_burst_destination(self):
        with patch.object(frames, "wait_for_photo", return_value=0.25) as wait:
            result = frames.measure_flip(self.iris, self.folder, "jpg")
        self.assertEqual(result["latencies_ms"], [250] * 19)
        self.assertEqual(result["burst_10_ms"], 250)
        self.assertEqual(self.iris.send.call_args_list, [call("key right")] * 19 + [call("key left")] * 11)
        self.assertEqual([c.args[1] for c in wait.call_args_list], self.files[1:] + [self.files[18], self.files[8]])

    def test_property_response_after_deadline_does_not_count(self):
        self.iris.get.side_effect = [(self.files[1], 0.2), ("8062", 31)]
        with patch.object(frames.time, "perf_counter", side_effect=[0, 31]):
            self.assertIsNone(frames.wait_for_photo(self.iris, self.files[1], 0, 30, 8062))

    def test_missing_file_and_failed_first_load_cannot_pass(self):
        self.iris.open_and_wait.return_value = None
        with self.assertRaisesRegex(RuntimeError, "first flip"):
            frames.measure_flip(self.iris, self.folder, "jpg")
        self.files[-1].unlink()
        with self.assertRaisesRegex(RuntimeError, "Missing flip"):
            frames.measure_flip(self.iris, self.folder, "jpg")

    def test_timeouts_on_any_step_including_burst_are_failures(self):
        for step in (0, 18, 19, 20):
            with self.subTest(step), patch.object(frames, "wait_for_photo", side_effect=[0.25] * step + [None]):
                with self.assertRaisesRegex(RuntimeError, "Timed out"):
                    frames.measure_flip(self.iris, self.folder, "jpg")


if __name__ == "__main__":
    unittest.main()
