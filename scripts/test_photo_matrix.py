"""Offline checks for the corpus recipe. The generate and verify commands run the real codecs."""

from contextlib import nullcontext
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

if __package__:
    from . import photo_matrix as matrix
    from ._script_loader import load_script
else:
    import photo_matrix as matrix
    from _script_loader import load_script


def swatches(layout):
    def pixel(point):
        x, y = point
        return matrix.frames.SWATCHES[layout[int(x >= 50) + 2 * int(y >= 75)]]

    return SimpleNamespace(size=(100, 150), width=100, height=150, getpixel=pixel)


class Recipe(unittest.TestCase):
    def test_exif_matrix_keeps_encoded_and_oriented_dimensions_separate(self):
        entries = list(matrix.cases(False, False))
        self.assertEqual(len({s["path"] for s in entries}), len(entries))
        for ext in ("jpg", "png", "webp", "tiff", "avif", "heic"):
            folder = "heic" if ext == "heic" else "exif"
            for tag, layout in enumerate(("RGBY", "GRYB", "YBGR", "BYRG", "RBGY", "BRYG", "YGBR", "GYRB"), 1):
                spec = next(s for s in entries if s["path"] == f"valid/{folder}/o{tag}.{ext}")
                self.assertEqual(spec["orientation"], tag)
                self.assertEqual(spec["layout"], layout)
                self.assertEqual(spec["size"], [1152, 768])
                self.assertEqual(spec["display_size"], [1152, 768] if tag < 5 else [768, 1152])
                matrix.check_pixels(swatches(layout), layout)

    def test_portable_scope_and_filename_controls(self):
        subset = list(matrix.cases(True, True))
        self.assertFalse(any("profile" in s or "embedded" in s for s in subset))
        self.assertEqual({s["mode"] for s in subset}, {"RGBA", "L", "CMYK", "RGB"})
        self.assertIn([400, 40000], [s["size"] for s in subset])
        names = {s["path"] for s in subset}
        self.assertTrue(all(name.startswith("valid/") for name in names))
        self.assertGreater(max(map(len, names)), 260)
        self.assertTrue(any(not name.isascii() for name in names))
        self.assertEqual(len(names) - len({name.casefold() for name in names}), 1)
        folded = [s["path"].casefold() for s in matrix.cases(True, False)]
        self.assertEqual(len(folded), len(set(folded)))
        self.assertTrue(all(name.startswith("negative/") for name in matrix.NEGATIVE))

    def test_heic_main_cannot_substitute_for_an_absent_or_wrong_thumbnail(self):
        spec = matrix.card("heic/o6.heic", orientation=6, embedded=True)
        info = {"size": [1152, 768], "orientation": 6, "embedded": True}
        embedded = swatches("BRYG")

        def open_image(path):
            image = embedded if "embedded" in path.name else swatches("BRYG")
            return nullcontext(SimpleNamespace(width=image.width, height=image.height, size=image.size,
                                               convert=lambda mode: image))

        pillow = SimpleNamespace(Image=SimpleNamespace(open=open_image))
        with patch.dict(sys.modules, {"PIL": pillow}), patch.object(matrix.subprocess, "run") as swift:
            def inspect():
                swift.return_value.stdout = json.dumps([info])
                return matrix.heic_evidence(Path("fixtures"), [spec], encode=False)

            self.assertEqual(inspect()[spec["path"]]["thumbnail_size"], [100, 150])
            self.assertIsNone(json.loads(swift.call_args.kwargs["input"])[0]["source"])
            embedded = swatches("RGBY")
            with self.assertRaisesRegex(ValueError, "swatches"):
                inspect()
            info["embedded"] = False
            with self.assertRaisesRegex(ValueError, "embedded item"):
                inspect()


class RenderMatrix(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.ui = load_script("test-photo-matrix.py")

    @staticmethod
    def view(item, layout):
        rgb = ([[value] * 3 for value in item["gray"]] if "gray" in item
               else [list(matrix.frames.SWATCHES[c]) for c in layout])
        result = dict(rgb=rgb, profiled=True, samples=1, elapsed_ms=75)
        if "alpha" in item:
            result.update(alpha=[[0, 0, 0], [20, 50, 100]])
        return result

    def setUp(self):
        rows = []
        for item in self.ui["specs"](False, True):
            views = [self.view(item, layout) for _, layout in self.ui["steps"](item)]
            reference = views[0]["rgb"] if "profile" in item or item["mode"] == "CMYK" else None
            source = item["display_size"] if max(item["size"]) <= 16384 else None
            rows.append(dict(case=item["path"], views=views, native=bool(source), source=source, output=source,
                             reference=reference))
        self.rows = {row["case"]: row for row in rows}
        rejected = [dict(case=name, retained=rows[0]["views"][0], recovered=rows[1]["views"][0])
                    for name, kind in matrix.NEGATIVE.items() if kind != "metadata-error"]
        self.data = dict(rows=rows, rejected=rejected, portable=False, case_pair=True)

    def test_expected_views_and_files_are_recomputed_from_the_recipe(self):
        summary = self.ui["verify_observations"](self.data, "macos")
        self.assertEqual((summary["frames"], summary["max_error"], summary["fallback"]), (167, 0, 2))
        fixtures = self.ui["expected_fixtures"](summary)
        self.assertNotIn("image-67", fixtures)  # missing.png
        self.assertIn("manifest", fixtures)
        self.assertEqual(len(fixtures), 72)

    def test_windows_tiff_matrix_requires_native_pixels(self):
        row = self.rows["valid/exif/o6.tiff"]
        with patch.dict(row, native=False, source=None, output=None), self.assertRaisesRegex(ValueError, "TIFF fallback"):
            self.ui["verify_observations"](self.data, "windows")

    def test_windows_requires_native_panorama_pixels(self):
        with self.assertRaisesRegex(ValueError, "panorama fallback"):
            self.ui["verify_observations"](self.data, "windows")
        for name, size, output in [("tall", [400, 40000], [10, 1024]), ("wide", [40000, 400], [1024, 10])]:
            self.rows[f"valid/large/{name}.png"].update(native=True, source=size, output=output)
        self.rows["valid/channels/cmyk.jpg"]["reference"] = None
        self.ui["verify_observations"](self.data, "windows")

    def test_windows_rejects_mpv_fallback_for_supported_jpeg_png_and_webp(self):
        for name, size, output in [("tall", [400, 40000], [10, 1024]), ("wide", [40000, 400], [1024, 10])]:
            self.rows[f"valid/large/{name}.png"].update(native=True, source=size, output=output)
        self.rows["valid/channels/cmyk.jpg"]["reference"] = None
        # Allowed Windows fallbacks (AVIF, HEIC, CMYK, damaged-metadata recovery) still pass.
        for allowed in ("valid/exif/o1.avif", "valid/heic/o1.heic", "valid/channels/cmyk.jpg",
                        "negative/damaged-exif.jpg", "negative/damaged-icc.png"):
            with self.subTest(allowed=allowed), patch.dict(
                self.rows[allowed], native=False, source=None, output=None
            ):
                summary = self.ui["verify_observations"](self.data, "windows")
                self.assertEqual(summary["fallback"], 1)
        # Supported JPEG, PNG, and non-ICC static WebP <= 16384 MUST stay native on Windows.
        for supported in (
            "valid/exif/o1.jpg",
            "valid/exif/o7.jpg",
            "valid/exif/o1.png",
            "valid/exif/o1.webp",
            "valid/large/48mp.jpg",
            "valid/alpha/transparency.png",
            "valid/alpha/transparency.webp",
            "valid/channels/gray.jpg",
            "valid/channels/gray.png",
            "valid/icc/p3.png",
            "valid/paths/UPPER.JPG",
            "valid/paths/相册 2026/猫 🐈 #01.JpEg",
        ):
            with self.subTest(supported=supported), patch.dict(
                self.rows[supported], native=False, source=None, output=None
            ), self.assertRaisesRegex(ValueError, "Windows mpv fallback"):
                self.ui["verify_observations"](self.data, "windows")

    def test_incomplete_evidence_and_substituted_frames_fail(self):
        for row, changes in [
            (self.data, dict(rejected=[])),
            (self.data["rejected"][0], dict(recovered=self.data["rejected"][0]["retained"])),
            (self.rows["valid/exif/o3.jpg"]["views"][1], dict(rgb=[[5, 5, 5]] * 4)),
            (self.rows["valid/exif/o7.jpg"], dict(native=False)),
            (self.rows["valid/icc/p3.png"]["views"][0], dict(profiled=False)),
            (self.rows["valid/alpha/transparency.png"]["views"][0], dict(alpha=[[0, 0, 0]] * 2)),
            (self.rows["valid/large/48mp.jpg"], dict(output=[640, 640])),
            (self.rows["valid/large/tall.png"], dict(source=[100, 100])),
            (self.rows["valid/heic/o1.heic"], dict(views=[])),
        ]:
            with self.subTest(changes=changes), patch.dict(row, changes), self.assertRaises(ValueError):
                self.ui["verify_observations"](self.data, "macos")


class Evidence(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def test_corruption_preserves_jpeg_payload_and_truncation_keeps_scan_header(self):
        folder = self.root / "valid/exif"
        folder.mkdir(parents=True)
        clean = b"\xff\xd8Exif\0\0MM\0*\0\0\0\x08data\xff\xda\x00\x06abcd" + b"p" * 80 + b"\xff\xd9"
        image = folder / "o1.jpg"
        image.write_bytes(clean)
        samples = matrix.broken_bytes(self.root)
        offset = clean.index(b"Exif") + 10
        damaged = samples["negative/damaged-exif.jpg"]
        self.assertEqual(damaged[:offset], clean[:offset])
        self.assertNotEqual(damaged[offset:offset + 4], clean[offset:offset + 4])
        self.assertEqual(damaged[offset + 4:], clean[offset + 4:])
        self.assertEqual(samples["negative/truncated.jpg"], clean[:clean.index(b"p" * 80)] + b"p" * 32)
        self.assertEqual(image.read_bytes(), clean)

    def test_existing_evidence_is_never_replaced_and_absent_fixture_must_stay_absent(self):
        with self.assertRaisesRegex(ValueError, "new directory"):
            matrix.generate(self.root, True)
        (self.root / "negative").mkdir()
        for path, kind in matrix.NEGATIVE.items():
            if kind != "missing":
                (self.root / path).touch()
        matrix.inventory(self.root, [])
        (self.root / "negative/missing.png").touch()
        with self.assertRaisesRegex(ValueError, "inventory"):
            matrix.inventory(self.root, [])

    def test_verifier_uses_the_recipe_for_paths_and_rejects_rewritten_hashes(self):
        original = dict(schema=matrix.SCHEMA, portable=True, case_pair=False,
                        cases=[{"path": "valid/one.jpg", "sha256": "a" * 64}])
        with patch.object(matrix, "prerequisites"), patch.object(matrix, "inspect", return_value=original) as inspect:
            path = self.root / "manifest.json"
            path.write_text(json.dumps(original), encoding="utf-8")
            self.assertEqual(matrix.verify(self.root), original)
            for field, value in (("path", "../escape"), ("sha256", "b" * 64)):
                changed = dict(original, cases=[dict(original["cases"][0], **{field: value})])
                path.write_text(json.dumps(changed), encoding="utf-8")
                with self.assertRaisesRegex(ValueError, "manifest"):
                    matrix.verify(self.root)
                inspect.assert_called_with(self.root, True, False, generate=False)


if __name__ == "__main__":
    unittest.main()
