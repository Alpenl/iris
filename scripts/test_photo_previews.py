"""Offline checks for fixture derivation and the RAW/JPEG XL receipt."""

from copy import deepcopy
from pathlib import Path
import runpy
import struct
import sys
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent
with patch.object(sys, "path", [str(SCRIPTS), *sys.path]):
    SUITE = runpy.run_path(str(SCRIPTS / "test-photo-previews.py"))


def observations(platform):
    rows = []
    for index, name in enumerate(SUITE["SEQUENCE"]):
        failed = name.startswith("truncated.")
        row = dict(name=name, generation=index + 1, selected=[1, 0, 2, 3, 4, 1, 5, 2][index], failed=failed)
        if not failed:
            source, output, embedded, colors = SUITE["expected"](name, platform)
            row.update(source=source, output=output, embedded=embedded,
                       stage="preview" if embedded else "full", pixels=[list(c) for c in colors])
        rows.append(row)
    return rows


class Previews(unittest.TestCase):
    def test_split_dng_keeps_bayer_samples_and_declares_two_contiguous_strips(self):
        data = SUITE["fixtures"]()
        self.assertEqual(data, SUITE["fixtures"]())
        self.assertEqual(data.keys(), set(SUITE["SEQUENCE"]))
        self.assertEqual(data["truncated.jxl"], data["plain.jxl"][:-1])
        dng, split = data["right.dng"], data["strips.dng"]
        a, b, left, right = struct.unpack("<IIII", split[len(dng):])
        self.assertEqual((b - a, left, right), (384 * 128 * 2,) * 3)
        self.assertEqual(dng[a:b + right], split[a:b + right])
        self.assertLess(len(data["truncated.dng"]), a)
        with self.assertRaises((ValueError, struct.error)):
            SUITE["split_sensor"](data["truncated.dng"])

    def test_previews_reject_false_success_stale_recovery_and_wrong_pixels(self):
        verify = SUITE["verify_observations"]
        for platform in ("windows", "macos"):
            good = observations(platform)
            verify(good, platform)
            with self.assertRaises(ValueError):
                verify(good, "macos" if platform == "windows" else "windows")
            for row, field, value in [
                (0, "generation", True), (1, "pixels", good[0]["pixels"]),
                (2, "source", [48, 32]), (3, "output", [256, 384]),
                (3, "pixels", [list(c) for c in SUITE["SENSOR"]]),
                (3, "embedded", 1), (3, "stage", "full"),
                (4, "failed", False), (4, "selected", 3), (5, "selected", 4),
                (6, "failed", False), (7, "failed", True), (7, "generation", 7),
            ]:
                with self.subTest(platform=platform, row=row, field=field):
                    bad = deepcopy(good)
                    bad[row][field] = value
                    with self.assertRaises(ValueError):
                        verify(bad, platform)


if __name__ == "__main__":
    unittest.main()
