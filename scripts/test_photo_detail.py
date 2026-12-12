"""Offline tests of the 1:1 pixel witness. No player, desktop or external encoder."""

import copy
from pathlib import Path
import runpy
import sys
import tempfile
import time
import unittest
from unittest.mock import Mock, patch

SCRIPTS = Path(__file__).resolve().parent
with patch.object(sys, "path", [str(SCRIPTS), *sys.path]):
    DETAIL = runpy.run_path(str(SCRIPTS / "test-photo-detail.py"))
UI = DETAIL["UI"]
RECT = (0, 0, 128, 112)


def enlarged_preview(image):
    """Box-filter to half resolution then enlarge back to exactly the original dimensions."""
    result = bytearray(len(image.rgb))
    for y in range(0, image.height, 2):
        for x in range(0, image.width, 2):
            offsets = [((y + dy) * image.width + x + dx) * 3 for dy in range(2) for dx in range(2)]
            rgb = bytes(sum(image.rgb[i + c] for i in offsets) // 4 for c in range(3))
            for i in offsets:
                result[i:i + 3] = rgb
    return UI["ui"]["ImageBuffer"](image.width, image.height, bytes(result))


class Detail(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "detail.png"
            DETAIL["write_fixture"](path, (256, 224))
            cls.png = path.read_bytes()
            cls.image = UI["ui"]["load_image_rgb"](path)
            cls.preview = enlarged_preview(cls.image)

    def observations(self):
        frames = DETAIL["frames"]
        source = list(DETAIL["SOURCE"])
        colors = frames.quadrants(self.image, RECT, 128)
        data = {}
        for name in ("mpv", "native"):
            native = name == "native"
            common = dict(native=native, ready=True, upgrading=False, path_match=True, surface=[1024, 768],
                          source=source)
            fit = dict(common, output=[1024, 768] if native else source, stage="fit" if native else "fallback",
                       label="25%", view=[0, 0, 0], colors=[list(colors[k]) for k in frames.CORNERS])
            actual = dict(common, output=source, stage="full" if native else "fallback", label="100%",
                          view=[2, 0, 0], **DETAIL["detail"](self.image, RECT, 128))
            data[name] = dict(ack_ms=2, ready_upper_ms=9, visible_upper_ms=23, fit=fit, actual=actual)
        return data

    def test_centered_full_detail_and_one_pixel_rounding(self):
        data = self.observations()
        DETAIL["verify_observations"](data)
        frame = data["native"]["actual"]
        self.assertEqual(frame["horizontal"][1:9], [0, 255] * 4)
        self.assertEqual(frame["vertical"][1:9], [255, 0] * 4)
        for dx, dy in ((1, -1), (-1, 1), (2, 0), (0, -2)):
            moved = DETAIL["detail"](self.image, (dx / 2, dy / 2, 128, 112), 128)
            self.assertEqual(DETAIL["matches"](moved, True), max(abs(dx), abs(dy)) <= 1)

    def test_enlarged_preview_keeps_colors_size_and_scale_but_fails_detail(self):
        low = DETAIL["detail"](self.preview, RECT, 128)
        data = self.observations()
        self.assertEqual(low["colors"], data["native"]["actual"]["colors"])
        for name in data:
            for axis in ("horizontal", "vertical"):
                changed = copy.deepcopy(data)
                changed[name]["actual"][axis] = low[axis]
                with self.assertRaisesRegex(ValueError, "unresolved detail"):
                    DETAIL["verify_observations"](changed)

    def test_receipt_rejects_missing_upgrades_wrong_path_bad_geometry_and_reordered_time(self):
        data = self.observations()
        for step, field, value in (("fit", "output", list(DETAIL["SOURCE"])), ("actual", "stage", "fit"),
                                   ("actual", "output", [1024, 768]), ("actual", "path_match", False),
                                   ("actual", "upgrading", True), ("actual", "surface", [1024, 600]),
                                   ("actual", "view", [2, 0.1, 0]), ("actual", "view", [1, 0, 0]),
                                   ("actual", "horizontal", [True] * 66), ("actual", "colors", []),
                                   (None, "ready_upper_ms", 24), (None, "visible_upper_ms", float("nan"))):
            with self.subTest(step=step, field=field, value=value):
                row = copy.deepcopy(data)
                target = row["native"]
                (target[step] if step else target)[field] = value
                with self.assertRaises(ValueError):
                    DETAIL["verify_observations"](row)
        del data["mpv"]
        with self.assertRaises(ValueError):
            DETAIL["verify_observations"](data)

    def test_metadata_ready_does_not_finish_until_sharp_pixels_arrive(self):
        folder = Path(self.enterContext(tempfile.TemporaryDirectory()))
        path = folder / "detail.png"
        s = Mock(private_dir=folder)
        low = UI["ui"]["encode_rgb_png"](256, 224, self.preview.rgb)
        images = [self.png, low]
        s.snap.side_effect = lambda shot: shot.write_bytes(images.pop())

        def get_prop(name):
            self.assertFalse(images, "synchronous mpv query during observation")
            return {"path": str(path), "video-params/w": "4096", "video-params/h": "3072",
                    "video-out-params/dw": "4096", "video-out-params/dh": "3072", "osd-width": "256",
                    "osd-height": "224", "video-zoom": "4", "video-pan-x": "0", "video-pan-y": "0"}[name]

        s.get_prop.side_effect = get_prop
        state = dict(media_ready=True, photo_upgrading=False, photo_zoom_label="100%", photo_native=False,
                     photo_stage="fallback", photo_view=[4, 0, 0], photo_source_size=None, photo_output_size=None)
        geometry = "video_rect=Some([0,0,128,112]) dock=None win=(128,112)"
        result = {}
        with patch.dict(UI, interaction=lambda s: state, reply=lambda s, cmd: geometry):
            frame = DETAIL["observe"](s, path, False, result, time.perf_counter())
        self.assertIs(frame["path_match"], True)
        self.assertEqual(s.snap.call_count, 2)
        self.assertLess(result["ready_upper_ms"], result["visible_upper_ms"])

    def test_native_waits_for_full_decode_and_does_not_query_mpv(self):
        folder = Path(self.enterContext(tempfile.TemporaryDirectory()))
        path = folder / "detail.png"
        s = Mock(private_dir=folder)
        s.snap.side_effect = lambda shot: shot.write_bytes(self.png)
        s.wait_for.return_value = (0, "[iris/control] photo-path-matches true")
        common = dict(media_ready=True, photo_zoom_label="100%", photo_native=True,
                      photo_view=[4, 0, 0], photo_source_size=list(DETAIL["SOURCE"]))
        preview = dict(common, photo_stage="preview", photo_output_size=[1024, 768], photo_upgrading=True)
        full = dict(common, photo_stage="full", photo_output_size=list(DETAIL["SOURCE"]), photo_upgrading=False)
        geometry = "video_rect=Some([0,0,128,112]) dock=None win=(128,112)"
        with patch.dict(UI, interaction=Mock(side_effect=[preview, full]), reply=lambda s, cmd: geometry):
            frame = DETAIL["observe"](s, path, True, {}, time.perf_counter())
        self.assertEqual(frame["stage"], "full")
        self.assertIs(frame["path_match"], True)
        s.snap.assert_called_once()
        s.get_prop.assert_not_called()


if __name__ == "__main__":
    unittest.main()
