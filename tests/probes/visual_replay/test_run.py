"""Only synthetic pixels in private temp dirs. No desktop, player or approved baselines."""

import contextlib
import hashlib
import io
import json
from pathlib import Path
import tempfile
import unittest
import zlib

import run
from plugin_ui_codecs import ImageBuffer, _png_chunk, encode_rgb_png

FROZEN = "a0453e7320117f7a67bff1612b89a83cf6a1cd97"
SCENES = "empty video fullscreen sidebar palette photo audio settings narrow floating".split()


def save(folder, data):
    (folder / "shots.json").write_text(json.dumps(data), encoding="utf-8")


def screenshot(folder, scene, width, height, rgb):
    image = encode_rgb_png(width, height, rgb)
    (folder / (scene + ".png")).write_bytes(image)
    return hashlib.sha256(image).hexdigest()


def fixture(folder, run_id, platform="windows"):
    folder.mkdir()
    data = dict(schema="iris.visual-replay/1", run_id=run_id * 32, platform=platform,
                source_commit=FROZEN, version="0.0.67", binary_sha256="1" * 64, host_sha256="2" * 64,
                fonts_sha256="3" * 64, media_sha256="4" * 64, steps_sha256="5" * 64,
                capture="own-window", scenes={})
    for index, name in enumerate(SCENES):
        width = 824 if name == "narrow" else 64
        w, h = width * 5 // 4, 10
        rgb = bytes((index, 0, 0)) * w * h
        data["scenes"][name] = dict(logical_size=[width, 8], scale_percent=125,
                                    window="floating" if name == "floating" else "main",
                                    png_sha256=screenshot(folder, name, w, h, rgb))
    save(folder, data)
    return data


class Replay(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.a, self.b = (Path(temp.name) / key for key in ("old-private", "other-private"))
        self.before = fixture(self.a, "a")
        self.after = fixture(self.b, "b")

    def invoke(self, *args):
        output = io.StringIO()
        with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
            code = run.main([str(self.a), str(self.b), *args])
        self.assertNotIn("private", output.getvalue())
        return code, json.loads(output.getvalue())

    def test_repeat_preserves_inputs_and_never_signs_off(self):
        def files():
            return {p: p.read_bytes() for folder in (self.a, self.b) for p in folder.iterdir()}
        original = files()
        code, result = self.invoke()
        self.assertEqual(code, 0)
        self.assertEqual(result["review"], "pending-human-review")
        self.assertEqual(set(result["scenes"]), set(SCENES))
        self.assertEqual(result["scenes"]["narrow"]["physical_size"], [1030, 10])
        self.assertTrue(all(not v["changed_pixels"] for v in result["scenes"].values()))
        self.assertEqual(self.invoke(), (code, result))
        self.assertEqual(original, files())

    def test_candidate_with_same_version_needs_independent_commit_and_binary(self):
        new = ["c" * 40, "0.0.67", "6" * 64]
        for folder, data in ((self.a, self.before), (self.b, self.after)):
            data["platform"] = "macos"
            save(folder, data)
        self.after["source_commit"] = new[0]
        save(self.b, self.after)
        self.assertEqual(self.invoke("--candidate", new[0], new[1], "1" * 64)[0], 2)
        self.after["binary_sha256"] = new[2]
        save(self.b, self.after)
        self.assertEqual(self.invoke()[0], 2)
        self.assertEqual(self.invoke("--candidate", new[0], "0.0.68", new[2])[0], 2)
        self.assertEqual(self.invoke("--candidate", *new)[0], 0)
        self.before["source_commit"] = new[0]
        save(self.a, self.before)
        self.assertEqual(self.invoke("--candidate", *new)[0], 2)

    def test_one_changed_pixel_off_sampling_grid_cannot_disappear(self):
        old = ImageBuffer(1024, 1024, bytes(1024 * 1024 * 3))
        new = ImageBuffer(1024, 1024, old.rgb[:3] + b"\xff" + old.rgb[4:])
        diff = run.difference(old, new)
        self.assertEqual(diff["changed_pixels"], 1)
        self.assertEqual(diff["bounds_px"], [1, 0, 2, 1])
        self.assertEqual(diff["max_channel_delta"], 255)

    def test_localizes_disjoint_edges_and_ranks_clipped_tiles(self):
        rgb = bytearray(bytes((1, 0, 0)) * 800)
        for pixel in (0, 798, 799):
            rgb[pixel * 3 + 2] = 17
        self.after["scenes"]["video"]["png_sha256"] = screenshot(self.b, "video", 80, 10, bytes(rgb))
        save(self.b, self.after)
        code, result = self.invoke()
        self.assertEqual(code, 1)
        diff = result["scenes"]["video"]
        self.assertEqual(diff["changed_pixels"], 3)
        self.assertEqual(diff["bounds_px"], [0, 0, 80, 10])
        self.assertEqual(diff["hotspots_px"], [[64, 0, 80, 10, 2], [0, 0, 64, 10, 1]])
        self.assertEqual(result["review"], "pending-human-review")

    def test_refuses_mixed_workload_duplicate_capture_and_same_size_different_scale(self):
        for key, value in [("run_id", "a" * 32), ("version", "0.0.68"), ("capture", "desktop"),
                           ("platform", "macos"), ("binary_sha256", "7" * 64),
                           *[(k + "_sha256", "8" * 64) for k in ("fonts", "host", "steps", "media")]]:
            with self.subTest(key=key):
                save(self.b, {**self.after, key: value})
                self.assertEqual(self.invoke()[0], 2)
        video = self.after["scenes"]["video"]
        video.update(logical_size=[80, 10], scale_percent=100)
        save(self.b, self.after)
        self.assertEqual(self.invoke()[0], 2)

    def test_refuses_incomplete_or_wrong_scene_and_substituted_pixels(self):
        scenes = self.after["scenes"]
        settings = scenes.pop("settings")
        save(self.b, self.after)
        self.assertEqual(self.invoke()[0], 2)
        scenes["settings"] = settings
        settings["window"] = "floating"
        save(self.b, self.after)
        self.assertEqual(self.invoke()[0], 2)
        settings["window"] = "main"
        save(self.b, self.after)
        (self.b / "settings.png").write_bytes((self.b / "photo.png").read_bytes())
        self.assertEqual(self.invoke()[0], 2)
        settings["png_sha256"] = scenes["photo"]["png_sha256"]
        save(self.b, self.after)
        self.assertEqual(self.invoke()[0], 2)

    def test_invalid_png_even_with_matching_digest(self):
        png = self.b / "photo.png"
        original = png.read_bytes()
        wrong_size = encode_rgb_png(10, 80, bytes([1]) * 2400)
        oversized = original[:33] + _png_chunk(b"IDAT", zlib.compress(bytes(2411))) + original[-12:]
        profile = original[:33] + _png_chunk(b"iCCP", b"unverified") + original[33:]
        for invalid in (original[:-1], original + b"tail", original[:-1] + b"\0", wrong_size, oversized, profile):
            png.write_bytes(invalid)
            self.after["scenes"]["photo"]["png_sha256"] = hashlib.sha256(invalid).hexdigest()
            save(self.b, self.after)
            self.assertEqual(self.invoke()[0], 2)

    def test_even_equal_sets_require_narrow_geometry_and_supported_platform(self):
        for folder, data in ((self.a, self.before), (self.b, self.after)):
            data["platform"] = "linux-x11"
            save(folder, data)
        self.assertEqual(self.invoke()[0], 2)
        for folder, data in ((self.a, self.before), (self.b, self.after)):
            data["platform"] = "windows"
            row = data["scenes"]["narrow"]
            row.update(logical_size=[820, 8], png_sha256=screenshot(folder, "narrow", 1025, 10, bytes(30750)))
            save(folder, data)
        self.assertEqual(self.invoke()[0], 2)

    def test_rejects_replaying_one_directory_and_an_overlarge_window(self):
        self.b = self.a
        self.assertEqual(self.invoke()[0], 2)
        self.before["scenes"]["video"]["logical_size"] = [1_000_000, 1_000_000]
        save(self.a, self.before)
        with self.assertRaisesRegex(run.Invalid, "invalid pixel count"):
            run.manifest(self.a)

    def test_duplicate_json_keys_and_missing_file_fail_closed(self):
        path = self.b / "shots.json"
        path.write_text('{"platform":"windows",' + path.read_text(encoding="utf-8")[1:], encoding="utf-8")
        self.assertEqual(self.invoke()[0], 2)
        save(self.b, self.after)
        (self.b / "palette.png").unlink()
        self.assertEqual(self.invoke()[0], 2)


if __name__ == "__main__":
    unittest.main()
