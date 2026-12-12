"""Check contact-sheet evidence without a desktop or any screenshot files."""
from copy import deepcopy
from pathlib import Path
import runpy
import sys
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent
with patch.object(sys, "path", [str(SCRIPTS), *sys.path]):
    gallery = runpy.run_path(str(SCRIPTS / "test-photo-gallery.py"))


def grid(start=0):
    return dict(first=start, end=start + 8, count=2048, columns=2, offset=-50 * start,
                row_height=100, bounds=[10, 15, 300, 320])


def evidence():
    def shot(name, start):
        return dict(name=name, elapsed_ms=20, attempts=2,
                    frames=[[gallery["colors"](i) for i in range(start, start + 6)] for _ in range(2)])

    views = [grid(2 * i) for i in range(14)]
    return dict(views=views, wheel=grid(48), first_ms=10, first_pixels_ms=30,
                sheets=[shot("first", 0), shot("wheel", 48), shot("return", 8), shot("end", 10),
                        shot("page", 14), shot("resize", 18), shot("home", 26)])


class GalleryEvidence(unittest.TestCase):
    def test_clipped_rows_and_last_card(self):
        g = grid()
        g.update(offset=-60, count=5, end=5)
        self.assertEqual([i for i, _ in gallery["cells"](g)], [2, 3, 4])
        g["first"] = 3
        with self.assertRaises(AssertionError):
            list(gallery["cells"](g))

    def test_require_both_frames_at_every_position(self):
        verify = gallery["verify_sheets"]
        good = evidence()
        verify(good)
        for i in range(len(good["sheets"])):
            for frame in range(2):
                with self.subTest(i=i, frame=frame), self.assertRaises(AssertionError):
                    data = deepcopy(good)
                    data["sheets"][i]["frames"][frame][-1] = gallery["colors"](0)
                    verify(data)

    def test_reject_placeholder_missing_card_and_stale_page(self):
        verify = gallery["verify_sheets"]
        for case in ("placeholder", "missing", "stale", "time", "empty"):
            data = evidence()
            sheets = data["sheets"]
            if case == "placeholder":
                sheets[0]["frames"][0][0] = [[14, 15, 17]] * 4
            elif case == "missing":
                sheets[1]["frames"][0].pop()
            elif case == "stale":
                sheets[1]["frames"] = sheets[0]["frames"]
            elif case == "time":
                data["first_pixels_ms"] = 11
            else:
                sheets.pop()
            with self.subTest(case=case), self.assertRaises(AssertionError):
                verify(data)


if __name__ == "__main__":
    unittest.main()
