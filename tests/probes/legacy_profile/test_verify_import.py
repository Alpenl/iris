"""Run unit and live-importer checks for legacy marks, folder rules, notes and history."""
from hashlib import sha256
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import run
import verify_import

DEVTOOLS_MARKER = b"the video probe requires its synthetic clip"
ORDINARY_MARKER = b"usage: iris "


def _resolve_ordinary_bin() -> tuple[Path | None, bool]:
    explicit = os.environ.get("IRIS_ORDINARY_BIN")
    if explicit:
        return Path(explicit), True
    repo = Path(__file__).resolve().parents[3]
    name = "iris.exe" if os.name == "nt" else "iris"
    candidate = repo / "target" / "debug" / name
    return (candidate if candidate.is_file() else None), False


def _classify_binary(binary: Path, explicit: bool) -> str:
    """Return 'ordinary', 'skip-devtools', or raise AssertionError on launch/config failure."""
    if not binary.is_file():
        raise AssertionError(f"IRIS_ORDINARY_BIN does not exist: {binary}")
    try:
        with tempfile.TemporaryDirectory(prefix="") as tmp:
            root = Path(tmp).resolve(strict=True)
            env = verify_import.restart.environment("windows" if os.name == "nt" else "profile", root, os.environ)
            probe_check = subprocess.run([str(binary.resolve(strict=True)), "--probe-video"],
                                         env=env, cwd=root, capture_output=True, timeout=15)
    except OSError as error:
        raise AssertionError(f"failed to launch iris binary {binary}: {error}") from None
    if ORDINARY_MARKER in probe_check.stderr:
        return "ordinary"
    if DEVTOOLS_MARKER in probe_check.stderr:
        if explicit:
            raise AssertionError(f"IRIS_ORDINARY_BIN points to a devtools build, ordinary build required: {binary}")
        return "skip-devtools"
    code = probe_check.returncode
    detail = f"rc={code} (0x{code & 0xffffffff:08x})" if code else "rc=0"
    raise AssertionError(
        f"iris binary failed to start as ordinary build ({detail}; check libmpv/DLL PATH): "
        f"stdout={probe_check.stdout!r} stderr={probe_check.stderr!r}"
    )


class VerifyImportHelpersTests(unittest.TestCase):
    def test_decode_time_markers_round_trips_and_rejects_corruption(self):
        digest = "ab" * 32
        payload = bytearray([1])
        payload.extend(digest.encode("ascii"))
        payload.extend(struct.pack("<H", 3))
        rows = [
            (6400, "east", "east", "blue"),
            (6400, "west", "west", "orange"),
            (185000, "beyond", "beyond duration", ""),
        ]
        for pos_ms, mid, label, color in rows:
            payload.extend(struct.pack("<Q", pos_ms))
            for field in (mid, label, color):
                encoded = field.encode("utf-8")
                payload.extend(struct.pack("<H", len(encoded)))
                payload.extend(encoded)
        got_digest, got_items = verify_import.decode_time_markers(bytes(payload))
        self.assertEqual(got_digest, digest)
        self.assertEqual(got_items, [
            dict(id="east", position_ms=6400, label="east", color="blue"),
            dict(id="west", position_ms=6400, label="west", color="orange"),
            dict(id="beyond", position_ms=185000, label="beyond duration", color=""),
        ])
        for bad in (bytes([2]) + bytes(payload[1:]), bytes(payload[:-1]), bytes(payload) + b"\x00"):
            with self.assertRaises(RuntimeError):
                verify_import.decode_time_markers(bad)

    def test_decode_folder_skip_validates_digest_and_bounds(self):
        digest = verify_import.directory_id(42, Path("/iris-fixture/A"), platform="darwin")
        other = verify_import.directory_id(42, Path("/iris-fixture/B"), platform="darwin")
        self.assertNotEqual(digest, other)
        blob = b"FS01" + digest + struct.pack("<HH", 8, 35)
        self.assertEqual(verify_import.decode_folder_skip(digest, blob), (8, 35))
        with self.assertRaises(RuntimeError):
            verify_import.decode_folder_skip(other, blob)
        with self.assertRaises(RuntimeError):
            verify_import.decode_folder_skip(digest, b"FS02" + blob[4:])
        with self.assertRaises(RuntimeError):
            verify_import.decode_folder_skip(digest, blob[:-1])

    def test_frozen_local_uri_escapes_special_bytes_canonically(self):
        if os.name == "nt":
            uri = verify_import.frozen_local_uri(Path(r"C:\猫\clip #1.mp4"))
            self.assertEqual(uri, "file:///C:/%E7%8C%AB/clip%20%231.mp4")
        else:
            uri = verify_import.frozen_local_uri(Path("/猫/clip #1.mp4"))
            self.assertEqual(uri, "file:///%E7%8C%AB/clip%20%231.mp4")

    def test_corpus_paths_fit_windows_max_path_under_80_char_temp(self):
        # 80 UTF-16 units for TEMP, separator, 8 random chars, '/s/', relative path, NUL.
        for name in run.corpus():
            self.assertLessEqual(80 + 1 + 8 + len("/s/" + name) + 1, 260, name)
        media_frame = "/m/n/notes/media.attachments/" + "a" * 64 + "/" + "b" * 64 + ".jpg"
        self.assertLessEqual(80 + 1 + 8 + len(media_frame) + 1, 260)

    def test_sha256_tree_detects_single_byte_change(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = root / "annotations.json"
            target.write_bytes(b"{}")
            before = verify_import.sha256_tree(root)
            self.assertEqual(before, {"annotations.json": sha256(b"{}").hexdigest()})
            target.write_bytes(b"{ }")
            self.assertNotEqual(verify_import.sha256_tree(root), before)

    def test_binary_classifier_distinguishes_override_devtools_and_launch_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            missing = root / "missing-iris"
            with self.assertRaisesRegex(AssertionError, "does not exist"):
                _classify_binary(missing, explicit=True)

            dummy = root / "iris"
            dummy.write_bytes(b"")
            with patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 1, b"", ORDINARY_MARKER)):
                self.assertEqual(_classify_binary(dummy, explicit=False), "ordinary")
                self.assertEqual(_classify_binary(dummy, explicit=True), "ordinary")

            devtools = subprocess.CompletedProcess([], 1, b"", b"iris-next-dev: " + DEVTOOLS_MARKER + b"\n")
            with patch.object(subprocess, "run", return_value=devtools):
                self.assertEqual(_classify_binary(dummy, explicit=False), "skip-devtools")
                with self.assertRaisesRegex(AssertionError, "devtools build"):
                    _classify_binary(dummy, explicit=True)

            dll_missing = subprocess.CompletedProcess([], 0xC0000135, b"", b"")
            with patch.object(subprocess, "run", return_value=dll_missing):
                with self.assertRaisesRegex(AssertionError, "0xc0000135"):
                    _classify_binary(dummy, explicit=False)

    def test_cli_fails_closed_when_binary_is_missing(self):
        with tempfile.TemporaryDirectory() as tmp:
            missing = Path(tmp) / "no-such-iris"
            result = subprocess.run(
                [sys.executable, "-B", str(Path(__file__).with_name("verify_import.py")),
                 "--ordinary-bin", str(missing)],
                capture_output=True, text=True, timeout=15,
            )
            self.assertEqual(result.returncode, 1)
            self.assertEqual(result.stdout, "")
            self.assertIn("legacy-profile verify-import failed:", result.stderr)
            self.assertNotIn("Traceback", result.stderr)


class LiveImporterVerificationTests(unittest.TestCase):
    def test_end_to_end_against_real_iris_data_importer(self):
        binary, explicit = _resolve_ordinary_bin()
        if binary is None:
            self.skipTest("ordinary iris binary not present; build with `cargo build --locked -p iris`")
        kind = _classify_binary(binary, explicit)
        if kind == "skip-devtools":
            self.skipTest("default target/debug/iris is a devtools build; set IRIS_ORDINARY_BIN or rebuild without devtools")
        summary = verify_import.verify(binary)
        self.assertTrue(summary["verified"])
        self.assertEqual(summary["annotations_items"], 3)
        self.assertEqual(summary["markers"], 3)
        self.assertEqual(summary["same_instant_ms"], 6400)
        self.assertEqual(summary["out_of_range_ms"], 185000)
        self.assertEqual(summary["folder_skips"], 2)
        self.assertIn("progress-and-watched-intervals", summary["checks"])
        self.assertIn("independent-recent-playlist", summary["checks"])
        self.assertIn("legacy-note-link-binding-and-ambiguity", summary["checks"])


if __name__ == "__main__":
    unittest.main()
