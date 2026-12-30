"""Offline counterexamples. No window, bus or desktop is opened here."""
from copy import deepcopy
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

import run


def fixture(session="linux-x11", nonce="1" * 16):
    env = dict(system="linux", architecture="x86_64", session_hint=session,
               distribution="ubuntu", os_version="24.04", glibc="2.39",
               mpv_files="found-load-untested")
    env.update({"pkg_config_" + key: "1.2" for key in run.platform["packages"](session)})
    inventory = run.platform["record"](session, env, "0" * 40, False, "2026-01-01T00:00:00Z")
    trial = [
        f"iris-probe: backend {session} software", "iris-probe: red frame 250 0 0",
        f"iris-seek: {nonce} 0 true x86_64 960 630 1 software 400000 5400000 5 5 12 18 20",
        "iris-probe: blue frame 0 0 250",
    ]
    observations = {
        "sample_surface_px": [960, 630] if session == "linux-x11" else [1280, 800],
        "screen_rect": [203, 135, 1163, 765] if session == "linux-x11" else None,
        "focus": [
            ["transport", 43, [5, 10, 48, 35]],
            ["seek-field", 79, [300, 300, 500, 348]],
            ["transport", 43, [5, 10, 48, 35]],
            ["photo-in", 43, [130, 600, 168, 625]],
            ["photo-fit", 62, [170, 600, 202, 625]],
            ["photo-actual", 62, [210, 600, 247, 625]],
        ],
        "video": [[1.5, 16, 0], [8.0, 0, 16]],
        "photo_stage": [0, 66, 960, 594],
        "photos": [[2, 22, "magenta", 106], [2, 100, "magenta", 480],
                   [2, 119, "magenta", 570], [3, 22, "green", 106], [2, 22, "magenta", 106]],
    }
    return run.record(inventory, "b" * 64, [run.seek.CLIP_SHA256, "c" * 64, "d" * 64],
                      trial, observations)


class Baseline(unittest.TestCase):
    def test_new_sample_never_implies_approval_or_a_linux_legacy_build(self):
        for session in ("linux-x11", "linux-wayland"):
            sample = run.verify(fixture(session))
            self.assertEqual(sample["decision"], "pending-human-review")
            self.assertIsNone(sample["old_reference"])
            self.assertEqual(sample["viewport"]["logical"], [960.0, 630.0])
            self.assertEqual(sample["viewport"]["scale"], 1.0)
            second = fixture(session, "2" * 16)
            self.assertEqual(run.compare(sample, second)["changes"], {})
            self.assertEqual(run.compare(sample, second)["decision"], "pending-human-review")

    def test_resealed_reports_still_need_real_focus_geometry_and_distinct_media(self):
        cases = [
            ("focus", 0, ["transport", 43, [-1, 10, 48, 35]]),
            ("focus", 1, ["transport", 43, [5, 10, 48, 35]]),
            ("focus", 2, ["transport", 43, [95, 10, 148, 35]]),
            ("focus", 4, ["photo-fit", 43, [170, 600, 202, 625]]),
            ("video", 0, [1.5, 12, 0]),
            ("video", 1, [8.0, 16, 0]),
            ("video", 1, [1.5, 0, 16]),
            ("photos", 1, [2, 100, "magenta", 106]),
            ("photos", 2, [2, 119, "magenta", 480]),
            ("photos", 3, [3, 22, "magenta", 106]),
            ("photos", 4, [3, 22, "green", 106]),
            ("photo_stage", 3, 580),
            ("screen_rect", 2, 1100),
        ]
        for field, index, bad in cases:
            with self.subTest(field=field, index=index):
                data = fixture()
                data["observations"][field][index] = bad
                self.reject(data)

    def reject(self, data):
        data["receipt_sha256"] = run.perf.receipt_digest(data)
        with self.assertRaises(ValueError):
            run.verify(data)

    def test_backend_scale_and_environment_cannot_be_laundered(self):
        bad = fixture("linux-wayland")
        bad["observations"]["screen_rect"] = [0, 0, 1280, 800]
        self.reject(bad)
        bad = fixture()
        bad["viewport"]["scale"] = 2.0
        self.reject(bad)
        bad = fixture()
        bad["trial"][0] = "iris-probe: backend linux-wayland software"
        self.reject(bad)
        bad = fixture()
        bad["trial"][3] = bad["trial"][1]
        self.reject(bad)
        bad = fixture()
        bad["inventory"]["observed"]["session_hint"] = "linux-wayland"
        self.reject(bad)
        for key, value in (("old_reference", "invented"), ("decision", "passed"),
                           ("path", "/home/private"), ("screenshot", "bytes")):
            self.reject(dict(fixture(), **{key: value}))

    def test_replay_needs_an_independent_measurement_and_matching_environment(self):
        left = fixture()
        with self.assertRaises(ValueError):
            run.compare(left, deepcopy(left))
        with self.assertRaises(ValueError):
            run.compare(left, fixture("linux-wayland", "2" * 16))
        right = fixture(nonce="2" * 16)
        right["observations"]["focus"][1][2][1] += 12
        right["receipt_sha256"] = run.perf.receipt_digest(right)
        change = run.compare(left, right)["changes"]["focus"]
        self.assertEqual(change["before"][1][2][1], 300)
        self.assertEqual(change["after"][1][2][1], 312)
        right["inventory"]["observed"]["os_version"] = "26.04"
        right["receipt_sha256"] = run.perf.receipt_digest(right)
        with self.assertRaises(ValueError):
            run.compare(left, right)

    def test_no_replacement_no_unknown_or_duplicate_fields(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "candidate.json"
            good = fixture()
            run.save(path, good)
            with self.assertRaises(FileExistsError):
                run.save(path, fixture("linux-wayland"))
            self.assertEqual(run.load(path), good)
            path.write_text(json.dumps(good).replace("{", '{"decision":"passed",', 1))
            with self.assertRaises(ValueError):
                run.load(path)
            path.write_text(json.dumps(dict(good, binary_sha256="e" * 64)))
            with self.assertRaises(ValueError):
                run.load(path)


class Samples(unittest.TestCase):
    def test_plate_requires_real_dominance_and_no_opposite_points(self):
        red, blue = 0xF91008, 0x0309F7
        self.assertEqual(run.plate_counts([red] * 16, "red"), [16, 0])
        self.assertEqual(run.plate_counts([blue] * 13 + [0] * 3, "blue"), [0, 13])
        for sample in ([red] * 15, [red] * 15 + [blue], [red] * 12 + [0] * 4):
            self.assertIsNone(run.plate_counts(sample, "red"))

    def test_band_counts_only_one_contiguous_color_across_adjacent_lines(self):
        a = [0] * 12 + [0xFF00FF] * 120 + [0] * 12
        b = [0x00FF00] * 143
        self.assertEqual(run.visible_band([a] * 6), ("magenta", 480))
        self.assertEqual(run.visible_band([b] * 6), ("green", 572))
        for rows in ([a] * 5, [a] * 6 + [b] * 6, [a, b] * 6, [[0xFF00FF, 0] * 120] * 6):
            self.assertIsNone(run.visible_band(rows))

    def test_full_surface_and_root_capture_are_rejected_before_image_access(self):
        display = Mock(root=1, window=2)
        display.active.return_value = True
        with self.assertRaises(ValueError):
            run.read_pixels(display, (0, 0, 1366, 900), [])
        display.window = display.root
        with self.assertRaises(ValueError):
            run.read_pixels(display, (0, 0, 128, 128), [])
        display.image.assert_not_called()
        display.window = 2
        display.pixel.side_effect = RuntimeError("read failed")
        with self.assertRaises(RuntimeError):
            run.read_pixels(display, (0, 0, 128, 128), [(10, 10)])
        display.destroy.assert_called_once_with(display.image.return_value)

    def test_window_extents_use_the_focused_native_node_and_window_coordinates(self):
        ui = object.__new__(run.Probe)
        node = Mock(path="/focus", role=43)
        ui.guard = Mock(return_value=Mock(focus=node.path))
        ui.call = Mock(return_value=(31, 12, 17, 16))
        ui.property = Mock(return_value="transport")
        self.assertEqual(ui.focused_box(node), ["transport", 43, [31, 12, 48, 28]])
        ui.call.assert_called_once_with(node, "Component", "GetExtents", "(iiii)", "(uint32 1,)")
        ui.guard.return_value.focus = "/other"
        with self.assertRaisesRegex(ValueError, "unfocused"):
            ui.focused_box(node)

    def test_changed_session_or_missing_packages_never_produce_a_comparison(self):
        good = fixture()
        other = fixture(nonce="2" * 16)
        other["inventory"]["observed"]["pkg_config_vulkan"] = None
        other["receipt_sha256"] = run.perf.receipt_digest(other)
        run.verify(other)
        with self.assertRaisesRegex(ValueError, "incompatible"):
            run.compare(good, other)
        with patch.object(run.sys, "platform", "darwin"), patch.object(run.linux, "desktop") as desktop:
            with self.assertRaisesRegex(ValueError, "Linux session required"):
                run.capture(Path("iris"), "linux-x11")
            desktop.assert_not_called()


if __name__ == "__main__":
    unittest.main()
