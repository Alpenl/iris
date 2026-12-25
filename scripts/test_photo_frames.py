"""Headless regression checks for photo-harness.py and icc-report.py."""
import json
import ntpath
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


class MediaPathTests(unittest.TestCase):
    def test_windows_canonicalizes_local_media_but_never_probes_shares(self):
        short = r"C:\Users\RUNNER~1\clip.mp4"
        full = r"C:\Users\Runner Admin\clip.mp4"
        local = {ntpath.normcase(short): full, ntpath.normcase(full): full}
        windows = Mock(name="windows", path=Mock(wraps=ntpath))
        windows.name = "nt"
        windows.path.realpath.side_effect = local.__getitem__
        with patch.object(frames, "os", windows), patch.object(frames.sys, "platform", "win32"):
            self.assertEqual(frames.normalized_media_path(short),
                             frames.normalized_media_path(r"\\?\C:\Users\Runner Admin\clip.mp4"))
            self.assertEqual(frames.normalized_media_path(r"\\?\UNC\Server\Share\clip.mp4"),
                             r"\\server\share\clip.mp4")
        self.assertEqual(windows.path.realpath.call_count, 2)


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

    def test_report_checks_both_files_and_rejects_missing_digests(self):
        source, snap = self.temp / "red-p3.png", self.temp / "snap.png"
        source.write_bytes(b"source")
        snap.write_bytes(b"frame")
        result = frames.icc_hashes(source, snap)
        verify = REPORT["verify_inputs"]
        with self.assertRaisesRegex(RuntimeError, "source_sha256"):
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
        ready = '{"media_ready":true,"photo_native":false}'
        self.simulate_replies(("interaction", 0.1, ready), ("interaction", 0.2, ready),
                              ("interaction", 0.2, ready))
        self.iris.get_prop.side_effect = [self.files[0], self.files[1], "8064", self.files[1], "8062"]
        self.assertEqual(frames.wait_for_media(self.iris, self.files[1], 0, 30, 8062), 0.5)
        self.assertEqual(self.iris.get_prop.call_args_list, [
            call("path"), call("path"), call("video-params/w"), call("path"), call("video-params/w")])

    def test_native_wait_requires_committed_matching_identity_and_finished_source_size(self):
        ready = dict(media_ready=True, photo_native=True, privacy=False, photo_upgrading=False,
                     photo_source_size=[8062, 6048])
        self.simulate_replies(
            ("interaction", 0.1, json.dumps(ready | {"photo_upgrading": True})),
            ("interaction", 0.1, json.dumps(ready | {"photo_source_size": [8064, 6048]})),
            ("interaction", 0.1, json.dumps(ready)), ("photo-path-matches", 0.1, "false"),
            ("interaction", 0.1, json.dumps(ready)), ("photo-path-matches", 0.1, "true"))
        self.assertAlmostEqual(frames.wait_for_media(self.iris, self.files[1], 0, 30, 8062), 0.6)
        self.iris.get_prop.assert_not_called()

    def test_reopening_probe_photo_for_exif_requires_a_new_commit(self):
        path = self.folder / "exif-o1.jpg"
        ready = dict(media_ready=True, photo_native=True, privacy=False, photo_upgrading=False,
                     photo_source_size=[3000, 2000], committed_generation=7)
        self.simulate_replies(
            ("open", 0.1, "7"), ("interaction", 0.1, json.dumps(ready)),
            ("interaction", 0.1, json.dumps(ready | {"committed_generation": 9})),
            ("photo-path-matches", 0.1, "true"))
        self.assertAlmostEqual(frames.open_media(self.iris, path, 30, 3000), 0.4)
        self.assertEqual(self.iris.send.call_args_list, [
            call(f"open {path}"), call("interaction"), call("interaction"),
            call(f"photo-path-matches {path.resolve()}")])

    def test_ui_flip_native_excludes_identity_round_trip_and_never_queries_mpv(self):
        ready = dict(media_ready=True, photo_native=True, privacy=False, photo_upgrading=False,
                     photo_source_size=[8062, 6048])
        for matches in ("false", "true"):
            self.simulate_replies(("state", 0.01, "pos=0 video=(8062, 6048)"),
                                  ("interaction", 0.01, json.dumps(ready)),
                                  ("photo-path-matches", 0.15, matches))
            if matches == "false":
                with self.assertRaisesRegex(RuntimeError, "Expected current photo"):
                    frames.ui_flip_step(self.iris, self.files[1], 8062, keys=())
            else:
                result = frames.ui_flip_step(self.iris, self.files[1], 8062, keys=())
                self.assertEqual(result["ready_ms"], 20)
        self.iris.get_prop.assert_not_called()

    def test_complete_sequence_and_burst_destination(self):
        with patch.object(frames, "wait_for_media", return_value=0.25) as wait:
            result = frames.measure_flip(self.iris, self.folder, "jpg")
        self.assertEqual(result["latencies_ms"], [250] * 19)
        self.assertEqual(result["burst_10_ms"], 250)
        self.assertEqual(self.iris.send.call_args_list, [call("key right")] * 19 + [call("key left")] * 11)
        self.assertEqual([c.args[1] for c in wait.call_args_list], self.files[1:] + [self.files[18], self.files[8]])

    def test_property_response_after_deadline_does_not_count(self):
        self.simulate_replies(("interaction", 31, '{"media_ready":true,"photo_native":false}'))
        self.iris.get_prop.side_effect = [self.files[1], "8062"]
        self.assertIsNone(frames.wait_for_media(self.iris, self.files[1], 0, 30, 8062))

    def test_plugin_window_rejects_a_late_video_size_reply(self):
        session = object.__new__(CODEC["IrisHarnessSession"])
        session.send, session.wait_for = self.iris.send, self.iris.wait_for
        ready = dict(media_ready=True, photo_native=False, committed_generation=2)
        self.simulate_replies(("open", 0.1, "0"), ("interaction", 0.2, json.dumps(ready)),
                              ("get path", 0.1, "= movie.mp4"), ("get video-params/w", 0.7, "= 640"))
        with self.assertRaisesRegex(TimeoutError, "media failed to load"):
            session.open_and_wait(Path("movie.mp4"), timeout=1)

    def test_missing_file_and_failed_first_load_cannot_pass(self):
        self.iris.open_and_wait.return_value = None
        with self.assertRaisesRegex(RuntimeError, "first flip"):
            frames.measure_flip(self.iris, self.folder, "jpg")
        self.files[-1].unlink()
        with self.assertRaisesRegex(RuntimeError, "Missing flip"):
            frames.measure_flip(self.iris, self.folder, "jpg")

    def test_timeouts_on_any_step_including_burst_are_failures(self):
        for step in (0, 18, 19, 20):
            with self.subTest(step), patch.object(frames, "wait_for_media", side_effect=[0.25] * step + [None]):
                with self.assertRaisesRegex(RuntimeError, "Timed out"):
                    frames.measure_flip(self.iris, self.folder, "jpg")

    def simulate_replies(self, *responses):
        clock = self.enterContext(patch.object(frames.time, "perf_counter", return_value=0.0))
        rows = iter(responses)

        def reply(prefix, timeout=20):
            command, elapsed, content = next(rows)
            self.assertEqual(prefix, f"[iris/control] {command} ")
            self.assertGreater(timeout, 0)
            clock.return_value += elapsed
            return clock.return_value, prefix + content

        self.iris.wait_for.side_effect = reply
        return clock

    def test_ui_flip_only_queries_mpv_after_current_cache_and_readiness(self):
        self.simulate_replies(("key", 0.05, "right handled=true"),
                              ("state", 0.02, "pos=0 video=(8064, 6048)"),
                              ("state", 0.01, "pos=0 video=(8062, 6048)"),
                              ("interaction", 0.03, '{"media_ready":false,"photo_native":false}'),
                              ("state", 0.01, "pos=0 video=(8062, 6048)"),
                              ("interaction", 0.01, '{"media_ready":true,"photo_native":false}'))
        self.iris.get_prop.side_effect = [self.files[1], "8062"]
        self.assertEqual(frames.ui_flip_step(self.iris, self.files[1], 8062), dict(
            file=self.files[1].name, ack_ms=50, probes=5, worst_reply_ms=30, ready_ms=130))
        self.assertEqual([c for c in self.iris.mock_calls if c[0] != "wait_for"], [
            call.send("key right"), call.send("state"), call.send("state"), call.send("interaction"),
            call.send("state"), call.send("interaction"), call.get_prop("path"), call.get_prop("video-params/w")])

    def test_ui_flip_rejects_invalid_readiness_late_replies_and_wrong_destinations(self):
        for value, elapsed, path, width, error in (
            ("1", 0.02, 1, "8062", "media_ready"), ("true", 31, 1, "8062", "late"),
            ("true", -0.01, 1, "8062", "Stale"), ("true", 0.02, 0, "8062", "Expected"),
            ("true", 0.02, 1, "8064", "Expected"),
        ):
            with self.subTest(error=error, path=path, width=width):
                self.simulate_replies(("state", 0.01, "pos=0 video=(8062, 6048)"),
                                      ("interaction", elapsed, '{"photo_native":false,"media_ready":' + value + '}'))
                self.iris.get_prop.side_effect = [self.files[path], width]
                with self.assertRaisesRegex(RuntimeError, error):
                    frames.ui_flip_step(self.iris, self.files[1], 8062, keys=())

    def test_ui_flip_rejects_unhandled_keys_and_incomplete_albums(self):
        self.simulate_replies(("key", 0.01, "right handled=false"))
        with self.assertRaisesRegex(RuntimeError, "Unhandled"):
            frames.ui_flip_step(self.iris, self.files[1], 8062)
        self.files[-1].unlink()
        with self.assertRaisesRegex(RuntimeError, "Missing flip"):
            frames.measure_ui_flip(self.iris, self.folder, "jpg")
        self.iris.send.assert_called_once_with("key right")

    def test_ui_flip_times_every_single_step_but_not_the_initial_open(self):
        with patch.object(frames, "ui_flip_step", side_effect=range(21)) as step:
            self.assertEqual(frames.measure_ui_flip(self.iris, self.folder, "jpg"),
                             dict(steps=list(range(1, 20)), burst=20))
        self.assertEqual(step.call_args_list, [call(self.iris, self.files[0], 8064, keys=(), timeout=60)] +
                         [call(self.iris, self.files[i], 8064 - i * 2) for i in range(1, 20)] +
                         [call(self.iris, self.files[9], 8046, keys=("left",) * 10, timeout=60)])

    def test_ui_flip_queues_burst_before_collecting_each_ack(self):
        clock = self.simulate_replies(("key", 0.06, "left handled=true"), ("key", 0.02, "left handled=true"),
                                      ("state", 0.01, "pos=0 video=(8064, 6048)"),
                                      ("interaction", 0.01, '{"media_ready":true,"photo_native":false}'))

        def sleep(seconds):
            clock.return_value += seconds

        frames.time.sleep.side_effect = sleep
        self.iris.get_prop.side_effect = [self.files[0], "8064"]
        result = frames.ui_flip_step(self.iris, self.files[0], 8064, keys=("left", "left"))
        self.assertEqual(self.iris.mock_calls[:2], [call.send("key left")] * 2)
        self.assertEqual(result["key_replies_ms"], [110, 80])
        self.assertEqual(result["ack_ms"], 110)
        self.assertEqual(result["ready_ms"], 100)

    def test_ui_flip_rejects_a_missing_or_misordered_middle_key(self):
        self.simulate_replies(("key", 0.01, "left handled=true"), ("key", 0.01, "right handled=true"))
        with self.assertRaisesRegex(RuntimeError, "unexpected left key"):
            frames.ui_flip_step(self.iris, self.files[0], 8064, keys=("left",) * 3)
        self.iris.get_prop.assert_not_called()


if __name__ == "__main__":
    unittest.main()
