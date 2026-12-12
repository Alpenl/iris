"""Offline checks of the synthetic inputs and animation evidence verifier."""

from copy import deepcopy
from pathlib import Path
import runpy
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
            dict(frame=i, paused=i == 2, ms=ms, rgb=[list(CHECKS["COLORS"][key]) for key in layout])
            for (i, ms), layout in zip(playback, layouts, strict=True)
        ]
    return {"samples": samples, "loop_file": ["no", "no"]}


class Animation(unittest.TestCase):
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
