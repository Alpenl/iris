"""Cross-check the photo reading receipt without launching a desktop or trusting action acknowledgements."""
import copy
from pathlib import Path
import runpy
import sys
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent
with patch.object(sys, "path", [str(SCRIPTS), *sys.path]):
    reader = runpy.run_path(str(SCRIPTS / "test-photo-reading.py"))


def observations():
    def card(layout):
        return [list(reader["frames"].SWATCHES[c]) for c in layout]

    photos = [card(s) for s in ("RGBY", "GBYR", "BYRG")]
    turn = [dict(index=1, retained=photos[a], to=b, recovered=photos[b]) for a, b in ((0, 2), (2, 0))]
    dates = {order: [dict(rank=i, rgb=photos[j]) for i, j in enumerate(source)]
             for order, source in (("Asc", [2, 0, 1]), ("Desc", [0, 2, 1]))}
    modes = {mode: dict(background=[[a]*3, [b]*3]*9, half=vals, solid=[36, 180, 96])
             for mode, a, b, vals in (("dark", 0, 0, [18, 90, 48]), ("light", 255, 255, [146, 218, 176]),
                                      ("checker", 128, 192, [82, 154, 112]))}
    return dict(default_native=True, errors=dict(cold=[0, 1], stopped=True, turns=turn), dates=dates,
                shuffle=[dict(index=i, rgb=photos[i]) for i in (0, 2, 1, 0)],
                long=dict(top=[0, 10000], step=[500, 10000], resized=[400, 8000], bottom=[8000, 8000],
                          first=card("RGRG"), last=card("BYBY")),
                alpha=dict(native=modes, mpv=copy.deepcopy(modes)))


class ReadingReceipt(unittest.TestCase):
    def test_platform_and_pixel_oracles(self):
        verify = reader["verify_observations"]
        good = observations()
        verify(good, "macos")
        verify({**good, "default_native": False}, "windows")
        with self.assertRaises(ValueError):
            verify(good, "windows")
        p3 = copy.deepcopy(good)
        for k, pixel in zip(("dark", "light", "checker"), ([24, 89, 48], [159, 217, 176], [127, 186, 145]), strict=True):
            p3["alpha"]["native"][k]["half"] = pixel
        verify(p3, "macos")
        with self.assertRaises(ValueError):
            verify({**p3, "default_native": False}, "windows")
        for path, value in (
            (("long", "bottom"), [300, 8000]), (("long", "last"), good["long"]["first"]),
            (("long", "step"), [float("nan"), 10000]), (("long", "resized"), [3, 8000]),
            (("shuffle", 1), good["shuffle"][0]), (("shuffle", 3), good["shuffle"][2]),
            (("errors", "stopped"), False), (("errors", "turns", 0, "retained"), good["long"]["last"]),
            (("dates", "Asc"), good["dates"]["Desc"]), (("alpha", "mpv", "dark", "half"), [0, 0, 0]),
            (("alpha", "native", "checker", "background"), [[128]*3]*18),
        ):
            with self.subTest(path=path), self.assertRaises(ValueError):
                data = copy.deepcopy(good)
                current = data
                for part in path[:-1]:
                    current = current[part]
                current[path[-1]] = value
                verify(data, "macos")


if __name__ == "__main__":
    unittest.main()
