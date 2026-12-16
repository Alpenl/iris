"""Offline checks of the synthetic inputs and animation evidence verifier."""

from copy import deepcopy
from pathlib import Path
import runpy
import struct
import sys
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent
with patch.object(sys, "path", [str(SCRIPTS), *sys.path]):
    CHECKS = runpy.run_path(str(SCRIPTS / "test-photo-animation.py"))
    from photo_animation import fixtures


def observations():
    samples = {}
    for name, layouts in CHECKS["LAYOUTS"].items():
        playback = ((1, 100), (2, 550), (2, 1650), (3, 2300), (4, 3100)) if len(layouts) == 5 else ((0, 100), (0, 1200))
        samples[name] = [
            dict(frame=i, paused=i == 2, ms=ms, open_ms=ms + 400, native=name != "panorama.bmp",
                 rgb=[list(CHECKS["COLORS"][key]) for key in layout])
            for (i, ms), layout in zip(playback, layouts, strict=True)
        ]
        if name in CHECKS["MOTION"]:
            for row in samples[name]:
                row["frame_ms"] = row["ms"] - 90
    foreground = {"pixels": [list(CHECKS["COLORS"]["G"])] * 2}
    for phase, frame, generation, ms in [
        ("pause", 4, 1, 10), ("private", 4, 1, 20), ("public", 4, 1, 1030), ("playing", 5, 1, 1530),
        ("missing", 5, 3, 1550), ("continued", 6, 3, 2180), ("covered", 6, 5, 2210),
        ("held", 6, 5, 3220), ("revealed", 7, 5, 3230), ("resumed", 8, 5, 3700), ("final", 8, 5, 3710),
    ]:
        foreground[phase] = dict(frame=frame, generation=generation, ms=ms,
                                 paused=phase in ("pause", "private", "public", "final"),
                                 private=phase in ("private", "revealed"), covered=phase in ("covered", "held"),
                                 match=phase not in ("private", "covered", "held", "revealed"))
    handoffs = [{name: deepcopy(samples[name]) for name in CHECKS["HANDOFF"]}
                for _ in range(CHECKS["REPEATS"])]
    return {"samples": samples, "handoffs": handoffs, "loop_file": ["no", "no"], "foreground": foreground}


class Animation(unittest.TestCase):
    def test_last_frame_hold_uses_observation_times_independent_of_capture_cost(self):
        verify = CHECKS["verify_observations"]
        data = observations()
        last, loop = data["handoffs"][-1]["motion.webp"][-2:]
        # The last frame lasted 800 ms but its screenshot took 500 ms longer.
        last["ms"] += 500
        last["open_ms"] += 500
        verify(data)
        for invalid in (None, True, -1, last["ms"] + 1, loop["frame_ms"] - 399):
            with self.subTest(observed=invalid), patch.dict(last, frame_ms=invalid), self.assertRaises(ValueError):
                verify(data)
        # A genuinely early loop must fail even if the screenshots are far apart.
        last["ms"] -= 500
        last["open_ms"] -= 500
        loop["frame_ms"] = last["frame_ms"] + 399
        with self.assertRaisesRegex(ValueError, "399 ms"):
            verify(data)

    def test_fixture_signatures_are_repeatable_and_cover_real_animation_controls(self):
        data = fixtures()
        self.assertEqual(data, fixtures())
        self.assertEqual(data.keys(), CHECKS["LAYOUTS"].keys())
        self.assertEqual(data["motion.gif"].count(b"\x21\xf9\x04"), 3)
        self.assertLess(data["poster.png"].index(b"IDAT"), data["poster.png"].index(b"fcTL"))
        self.assertLess(data["motion.apng"].index(b"fcTL"), data["motion.apng"].index(b"IDAT"))
        self.assertEqual(data["motion.webp"].count(b"ANMF"), 3)
        self.assertNotIn(b"acTL", data["still.png"])
        self.assertNotIn(b"ANMF", data["still.webp"])
        for name, size in (("still.bmp", (192, 128)), ("panorama.bmp", (17408, 272))):
            self.assertEqual(data[name][:2], b"BM")
            dib = 108 if name == "panorama.bmp" else 40
            self.assertEqual(struct.unpack_from("<II", data[name], 10), (14 + dib, dib))
            self.assertEqual(struct.unpack_from("<ii", data[name], 18), size)

    def test_native_stills_and_real_mpv_handoff_must_both_be_observed(self):
        verify = CHECKS["verify_observations"]
        for name, native in (("still.webp", False), ("still.webp", 1), ("still.bmp", False), ("panorama.bmp", True)):
            data = observations()
            data["handoffs"][-1][name][-1]["native"] = native
            with self.subTest(name=name, native=native), self.assertRaises(ValueError):
                verify(data)
        data = observations()
        del data["samples"]["panorama.bmp"]
        with self.assertRaises(ValueError):
            verify(data)
        for name in ("still.webp", "still.bmp", "panorama.bmp"):
            data = observations()
            for row in data["handoffs"][0][name]:
                row["ms"] += CHECKS["PRESENTATION_LIMIT_MS"]
                row["open_ms"] += CHECKS["PRESENTATION_LIMIT_MS"]
            with self.subTest(late=name), self.assertRaises(ValueError):
                verify(data)

    def test_open_clock_includes_load_and_stays_anchored_to_the_same_request(self):
        data = observations()
        rows = data["samples"]["still.bmp"]
        for row in rows:
            row["open_ms"] += 800
        CHECKS["verify_observations"](data)
        for wrong in (False, 0, rows[0]["open_ms"] + 5):
            rows[0]["open_ms"] = wrong
            with self.assertRaises(ValueError):
                CHECKS["verify_observations"](data)

    def test_foreground_retains_pause_privacy_and_frame_identity_across_failed_opens(self):
        verify = CHECKS["verify_observations"]
        for phase, key, value in [
            ("private", "match", True), ("private", "paused", False), ("public", "generation", 2),
            ("playing", "frame", 4), ("missing", "generation", 1), ("continued", "frame", 5),
            ("covered", "covered", False), ("held", "frame", 7), ("held", "ms", 2300),
            ("revealed", "frame", 6), ("resumed", "frame", 7), ("final", "frame", True),
        ]:
            with self.subTest(phase=phase, key=key):
                bad = observations()
                bad["foreground"][phase][key] = value
                with self.assertRaises(ValueError):
                    verify(bad)
        bad = observations()
        bad["foreground"]["pixels"] = [[255, 0, 0]] * 2
        with self.assertRaises(ValueError):
            verify(bad)
        del bad["foreground"]
        with self.assertRaises(ValueError):
            verify(bad)

    def test_still_transition_keeps_outgoing_pixels_and_bounds_actual_presentation(self):
        verify = CHECKS["verify_observations"]
        data = observations()
        rows = data["samples"]["still.png"]
        rows.insert(0, dict(frame=0, paused=False, ms=20, open_ms=420, native=True, rgb=[[255, 0, 0]] * 2))
        verify(data)
        for index, pixels in ((0, [[0, 255, 0]] * 2), (1, [[255, 0, 0]] * 2)):
            bad = deepcopy(data)
            bad["samples"]["still.png"][index]["rgb"] = pixels
            with self.assertRaises(ValueError):
                verify(bad)
        for row in rows[1:]:
            row["ms"] += CHECKS["PRESENTATION_LIMIT_MS"]
            row["open_ms"] += CHECKS["PRESENTATION_LIMIT_MS"]
        with self.assertRaises(ValueError):
            verify(data)

    def test_each_handoff_needs_native_pixels_and_a_stable_replacement_without_black(self):
        verify = CHECKS["verify_observations"]
        for change in ("omit", "black", "old-swap", "stale", "missing-animation"):
            data = observations()
            sample = data["handoffs"][-1]
            rows = sample["still.png"]
            if change == "omit":
                data["handoffs"].pop()
            elif change == "black":
                rows.insert(0, dict(frame=0, paused=False, ms=20, open_ms=420, native=True, rgb=[[0, 0, 0]] * 2))
            elif change == "old-swap":
                rows.insert(0, dict(frame=0, paused=False, ms=20, open_ms=420, native=True, rgb=[[0, 0, 255]] * 2))
            elif change == "stale":
                rows[-1]["rgb"] = [[255, 0, 0]] * 2
            else:
                del sample["motion.webp"]
            with self.subTest(change=change), self.assertRaises(ValueError):
                verify(data)

    def test_loading_cover_is_a_transient_only_and_cannot_replace_a_pixel_witness(self):
        verify = CHECKS["verify_observations"]
        data = observations()
        cover = [[14, 15, 17]] * 2
        rows = data["samples"]["still.png"]
        rows.insert(0, dict(frame=0, paused=False, ms=28, open_ms=428, native=True, rgb=cover))
        rows.insert(0, dict(frame=0, paused=False, ms=11, open_ms=411, native=True, rgb=[[255, 0, 0]] * 2))
        verify(data)
        for i, pixels in ((1, [[0, 0, 0]] * 2), (1, [[14, 15, 17], [255, 0, 0]]),
                          (1, [[14.0, 15, 17]] * 2), (2, cover), (3, cover)):
            with self.subTest(i=i, pixels=pixels), patch.dict(rows[i], rgb=pixels), self.assertRaises(ValueError):
                verify(data)
        for row in rows[2:]:
            row["ms"] += CHECKS["PRESENTATION_LIMIT_MS"]
            row["open_ms"] += CHECKS["PRESENTATION_LIMIT_MS"]
        with self.assertRaises(ValueError):
            verify(data)

    def test_receipt_needs_pixels_pause_loop_and_fresh_stills(self):
        verify = CHECKS["verify_observations"]
        original = observations()
        verify(original)
        for key, value in [("frame", True), ("paused", 0), ("ms", -1), ("rgb", [[0, 0, 0]] * 2)]:
            bad = deepcopy(original)
            bad["samples"]["motion.gif"][0][key] = value
            with self.assertRaises(ValueError):
                verify(bad)
        for name, row, key, value in [
            ("motion.webp", 3, "rgb", [[0, 0, 255]] * 2),  # stale disposal
            ("motion.apng", 4, "frame", 3),
            ("poster.png", 2, "paused", False),
            ("motion.gif", 2, "ms", 620),
            ("still.png", 1, "frame", 1),
            ("still.webp", 1, "rgb", [[255, 0, 0]] * 2),
        ]:
            bad = deepcopy(original)
            bad["samples"][name][row][key] = value
            with self.assertRaises(ValueError):
                verify(bad)
        original["loop_file"][1] = "inf"
        with self.assertRaises(ValueError):
            verify(original)


if __name__ == "__main__":
    unittest.main()
