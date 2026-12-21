"""Offline receiver and receipt regressions. These tests open no window or pasteboard."""
import hashlib
import struct
import unittest
from unittest.mock import patch
import zlib

if __package__:
    from ._script_loader import load_script
    from .photo_transfer_receivers import EXPECTED, SIGNATURE, authorized_desktop, verify_dib, verify_png
else:
    from _script_loader import load_script
    from photo_transfer_receivers import EXPECTED, SIGNATURE, authorized_desktop, verify_dib, verify_png

SCRIPT = load_script("test-photo-transfer.py")


def png(pixels=EXPECTED, mode=0, extra=b""):
    chunk = SCRIPT["UI"]["ui"]["_png_chunk"]
    raw = bytearray()
    for i, channel in enumerate(pixels):
        if i % 8 == 0:
            raw.append(mode)
        left = pixels[i - 4] if i % 8 >= 4 else 0
        up = pixels[i - 8] if i >= 8 else 0
        corner = pixels[i - 12] if i >= 8 and i % 8 >= 4 else 0
        paeth = SCRIPT["UI"]["ui"]["_paeth_predictor"](left, up, corner)
        raw.append((channel - (0, left, up, (left + up) // 2, paeth)[mode]) & 255)
    return (SIGNATURE + chunk(b"IHDR", struct.pack(">IIBBBBB", 2, 3, 8, 6, 0, 0, 0))
            + extra + chunk(b"IDAT", zlib.compress(bytes(raw))) + chunk(b"IEND", b""))


class PhotoTransferTests(unittest.TestCase):
    def test_keyboard_activation_waits_for_the_menu_hit_targets_to_change(self):
        menu = SCRIPT["menu"]
        closed = dict(active=True, focus="closed", rendered_menu=False)
        showing = dict(closed, focus="none", rendered_menu=True)
        rows = iter([closed, dict(showing, rendered_menu=False), showing,
                     dict(showing, focus="export"), dict(closed, rendered_menu=True), closed])
        actions = []

        class Session:
            def query_ui_json(self):
                return {"window": {"w": 1000, "h": 750}}

        with patch.dict(menu.__globals__, controls=lambda _: next(rows), reply=lambda *_: "ok",
                        key=lambda _, k: actions.append(k)):
            menu(Session(), "export")
        self.assertEqual(actions, ["home", "enter"])
        self.assertIsNone(next(rows, None))

    def test_require_desktop_opt_in_and_hosted_windows(self):
        env = {"GITHUB_ACTIONS": "true", "RUNNER_ENVIRONMENT": "github-hosted", "RUNNER_OS": "Windows"}
        self.assertFalse(authorized_desktop(False, "darwin", {}))
        self.assertTrue(authorized_desktop(True, "darwin", {}))
        self.assertFalse(authorized_desktop(False, "win32", env))
        self.assertFalse(authorized_desktop(True, "win32", {}))
        self.assertFalse(authorized_desktop(True, "win32", {**env, "RUNNER_ENVIRONMENT": "self-hosted"}))
        self.assertTrue(authorized_desktop(True, "win32", env))

    def test_png_verification_checks_alpha_metadata_filters_and_crc(self):
        for mode in range(5):
            self.assertEqual(verify_png(png(mode=mode)), hashlib.sha256(EXPECTED).hexdigest())
        chunk = SCRIPT["UI"]["ui"]["_png_chunk"]
        for damaged in (png()[:-1], png() + b"trailing", png(EXPECTED[:3] + b"\xff" + EXPECTED[4:]),
                        png(extra=chunk(b"tEXt", b"author\0private")), SCRIPT["oriented_png"](),
                        png()[:-2] + b"\0\0"):
            with self.assertRaises(AssertionError):
                verify_png(damaged)

    def test_dib_verification_rejects_wrong_row_order_alpha_and_private_profiles(self):
        data = bytearray(148)
        struct.pack_into("<IiiHHII", data, 0, 124, 2, -3, 1, 32, 3, 24)
        struct.pack_into("<5I", data, 40, 0xff0000, 0xff00, 0xff, 0xff000000, 0x73524742)
        data[124:] = EXPECTED
        data[124::4], data[126::4] = data[126::4], data[124::4]
        verify_dib(data)
        for index in (8, 52, 112, 116, 124, 127):
            broken = data.copy()
            broken[index] ^= 1
            with self.assertRaises(AssertionError):
                verify_dib(broken)

    def test_receipt_binds_pixels_filter_and_private_state(self):
        digest = hashlib.sha256(EXPECTED).hexdigest()
        good = {"receiver": "NSImage+NSURL", "image_rgba": digest, "screenshot_rgba": digest,
                "file_references": 1, "matched": [2, 1, 2], "copied": [2, 1, 2, 1],
                "renamed": [1, 1, 2, 0], "failed": [0, 0, 0, 1],
                "originals_unchanged": True, "existing_preserved": True, "replacement_blocked": True,
                "private_controls": [False, False]}
        verify = SCRIPT["verify_observations"]
        verify(good, "macos")
        with self.assertRaises(ValueError):
            verify(good, "windows")
        for field, wrong in (("matched", [2, 2, 2]), ("private_controls", [False, True]), ("file_references", True),
                             ("copied", [2, 2, 2, 1]), ("renamed", [1, 1, 1, 0]), ("failed", [0, 0, 0, 0]),
                             ("image_rgba", "a" * 64), ("existing_preserved", 1)):
            with self.assertRaises(ValueError):
                verify({**good, field: wrong})


if __name__ == "__main__":
    unittest.main()
