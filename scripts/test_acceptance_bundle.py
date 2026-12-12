"""End-to-end export and verification with synthetic screenshots and offline receipts."""
import hashlib
import json
import os
from pathlib import Path
import struct
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import zipfile
import zlib

if __package__:
    from . import acceptance_bundle as bundle, performance
else:
    import acceptance_bundle as bundle
    import performance


def report():
    return {
        "schema": 1, "source_commit": "a" * 40, "version": "0.0.35", "source_dirty": False,
        "platform": "macos", "arch": "arm64", "ci_verified": None,
        "records": {
            "photo-mode": {"status": "failed", "summary": "process-failed", "build_mode": "release"},
            "folder-skips": {"status": "passed", "summary": "Checked", "source_commit": "a" * 40,
                             "executable_sha256": "b" * 64, "result_sha256": "c" * 64},
            "ignored-tests": {"status": "not_run", "summary": "No run recorded"},
            "updater": {"status": "invalid", "summary": "<script>alert(1)</script>",
                        "command": "unsafe-shell", "log": "private-home"},
        },
        "matrix": {"A01": {"title": "Plugin coverage", "status": "partial", "records": ["ignored-tests"]}},
        "history": [{"status": "historical", "source_commit": "d" * 40, "path": "/private-home/test"}],
    }


def png(width=1, height=1, data=b"\0\xff\0\0", private=True):
    def chunk(kind, content):
        return len(content).to_bytes(4, "big") + kind + content + zlib.crc32(kind + content).to_bytes(4, "big")

    return (bundle.PNG + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + (chunk(b"tEXt", b"Author\0private-home") if private else b"")
            + chunk(b"IDAT", zlib.compress(data)) + chunk(b"IEND", b""))


def jpeg(private=True):
    # One gray pixel. The DC and AC tables each have one 1-bit code.
    def segment(marker, payload):
        return b"\xff" + bytes([marker]) + (len(payload) + 2).to_bytes(2, "big") + payload

    table = b"\x01" + bytes(16)
    return (b"\xff\xd8" + (segment(0xE1, b"Exif\0\0private-home") if private else b"")
            + segment(0xDB, b"\0" + bytes([1] * 64)) + segment(0xC0, b"\x08\0\x01\0\x01\x01\x01\x11\0")
            + segment(0xC4, b"\0" + table + b"\x10" + table) + segment(0xDA, b"\x01\x01\0\0?\0")
            + b"?\xff\xd9")


def capture(key, latency, machine="test"):
    commit = key * 40
    run = dict(schema=1, source_commit=commit, label="private-home", runs=2,
               host={"arch": machine, "home": "/private-home"}, harness={"sha256": {"observer": "c" * 64}},
               binaries={"runtime": {"version": "0.0.35", "build": "release", "arch": "arm64",
                                     "source_commit": commit, "sha256": key * 64}},
               samples={"runtime": [{"offset_ns": i, "values": {"runtime.wall_ms": latency}} for i in (1, 2)]},
               fixtures={"runtime": {"plugins": "fixture"}}, missing={}, errors={})
    run["metrics"] = performance.metrics(run)
    run["receipt_sha256"] = performance.receipt_digest(run)
    return run


class BundleTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.output = self.root / "report/evidence.zip"

    def file(self, name, raw):
        path = self.root / name
        path.write_bytes(json.dumps(raw).encode() if isinstance(raw, dict) else raw)
        return path

    def test_archive_preserves_failures_reproduction_binary_provenance_and_only_safe_assets(self):
        attachments = [self.file("private-home.png", png()), self.file("sensitive.jpeg", jpeg()),
                       self.file("receipt.json", {"status": "passed", "token": "private-home",
                                                   "path": "C:\\private-home\\file"}),
                       self.file("other.json", {"status": "failed", "raw": "private-home"})]
        bundle.write_bundle(self.output, report(), attachments)
        data = bundle.verify_bundle(self.output)
        self.assertEqual(data["records"]["photo-mode"]["status"], "failed")
        self.assertEqual(data["records"]["updater"]["status"], "invalid")
        self.assertEqual(data["records"]["ignored-tests"]["status"], "not_run")
        self.assertEqual(data["untested_platforms"], ["macos-x86_64", "windows-x86_64"])
        self.assertEqual(data["attachments"][2]["kind"], "unverified")
        self.assertEqual(data["attachments"][3]["declared_status"], "failed")
        with zipfile.ZipFile(self.output) as archive:
            self.assertEqual(archive.read("assets/01.png"), png(private=False))
            self.assertEqual(archive.read("assets/02.jpg"), jpeg(private=False))
            page = archive.read("index.html").decode()
            for value in ("process-failed", "a" * 40, "b" * 64, "c" * 64, "test-photo-mode.py",
                          "--release", 'img src="assets/01.png"', "default-src 'none'"):
                self.assertIn(value, page)
            for line in archive.read("SHA256SUMS").decode().splitlines():
                digest, name = line.split("  ")
                self.assertEqual(digest, hashlib.sha256(archive.read(name)).hexdigest())
        for forbidden in (b"<script", b"unsafe-shell", b"private-home", b"sensitive.jpeg", b"https://"):
            self.assertNotIn(forbidden, self.output.read_bytes())

    def test_unrun_checkout_does_not_claim_current_platform_or_credit_unverified_attachments(self):
        data = report()
        data["records"] = {"new-run": {"status": "not_run", "summary": "No run recorded"}}
        asserted = self.file("claim.json", {"status": "passed", "source_commit": "a" * 40})
        bundle.write_bundle(self.output, data, [asserted])
        received = bundle.verify_bundle(self.output)
        self.assertEqual(received["untested_platforms"], list(bundle.PLATFORMS))
        self.assertEqual(received["records"]["new-run"]["status"], "not_run")
        self.assertEqual(received["attachments"][0]["kind"], "unverified")

    def test_reproducible_archive_requires_fresh_destination_and_preserves_existing_bytes(self):
        bundle.write_bundle(self.output, report(), [])
        contents = self.output.read_bytes()
        with self.assertRaises(ValueError):
            bundle.write_bundle(self.output, report(), [])
        self.assertEqual(self.output.read_bytes(), contents)
        other = self.root / "other.zip"
        bundle.write_bundle(other, report(), [])
        self.assertEqual(other.read_bytes(), contents)
        with patch.object(bundle, "verify_bundle", side_effect=ValueError):
            with self.assertRaises(ValueError):
                bundle.write_bundle(self.root / "partial.zip", report(), [])
        self.assertFalse((self.root / "partial.zip").exists())

    def test_comparisons_are_recomputed_and_preserve_non_comparability(self):
        baseline = self.file("base.json", capture("a", 123))
        for machine in ("test", "other"):
            with self.subTest(machine=machine):
                output = self.root / f"{machine}.zip"
                candidate = self.file("candidate.json", capture("b", 105, machine))
                bundle.write_bundle(output, report(), [baseline, candidate])
                pair = bundle.verify_bundle(output)["performance"][0]["metrics"]["runtime.wall_ms"]
                if machine == "test":
                    self.assertEqual(pair["delta"], {"p50": -18, "p95": -18})
                else:
                    self.assertEqual(pair["reason"], "different host or Python")
                    self.assertNotIn("delta", pair)
                self.assertNotIn(b"private-home", output.read_bytes())

    def test_failed_measurement_is_visible_and_cannot_produce_a_false_improvement(self):
        baseline = self.file("baseline.json", capture("a", 123))
        failed = capture("b", 80)
        failed["errors"]["runtime"] = ["private-home"]
        failed["metrics"] = performance.metrics(failed)
        failed["receipt_sha256"] = performance.receipt_digest(failed)
        bundle.write_bundle(self.output, report(), [baseline, self.file("broken.json", failed)])
        result = bundle.verify_bundle(self.output)
        pair = result["performance"][0]["metrics"]["runtime.wall_ms"]
        self.assertEqual(result["attachments"][1]["failures"], 1)
        self.assertEqual(pair["after"]["status"], "partial")
        self.assertNotIn("delta", pair)
        self.assertNotIn(b"private-home", self.output.read_bytes())

    def test_checksum_and_resealed_false_summary_are_both_rejected(self):
        tampered = capture("a", 22)
        tampered["metrics"]["runtime.wall_ms"]["p50"] = 44
        for _ in range(2):
            with self.assertRaises(ValueError):
                bundle.write_bundle(self.output, report(), [self.file("invalid.json", tampered)])
            tampered["receipt_sha256"] = performance.receipt_digest(tampered)
        self.assertFalse(self.output.exists())

    def test_non_images_oversized_frames_corrupt_pixels_and_arbitrary_json_are_rejected(self):
        for ext, raw in (("gif", b"GIF89a"), ("png", b"<svg onload='alert(1)'>"),
                         ("png", png(width=32768)), ("png", png(data=bytes(1 << 20))),
                         ("png", png()[:-1]), ("jpg", b"\xff\xd8<script>\xff\xd9"),
                         ("jpg", jpeg() + b"extra"), ("json", b'{"status":"failed","status":"passed"}'),
                         ("json", {"access_token": "private-home"}), ("json", b'{"status":"passed","x":NaN}')):
            with self.subTest(ext=ext, size=len(raw)), self.assertRaises(ValueError):
                bundle.write_bundle(self.output, report(), [self.file("sample." + ext, raw)])
        self.assertFalse(self.output.exists())

    def test_windows_handle_identity_is_checked_independently_of_path_identity(self):
        path = self.file("sample.png", png())
        info = path.stat()
        attrs = {key: getattr(info, key) for key in ("st_mode", "st_size", "st_nlink", "st_dev",
                                                    "st_mtime_ns", "st_ctime_ns")}
        first = SimpleNamespace(st_ino=info.st_ino + 1, **attrs)
        changed = SimpleNamespace(st_ino=info.st_ino + 2, **attrs)
        with patch.object(os, "name", "nt"), patch.object(os, "fstat", side_effect=[first, first, first, changed]):
            self.assertEqual(bundle._read(path, bundle.FILE_LIMIT), png())
            with self.assertRaisesRegex(ValueError, "changed"):
                bundle._read(path, bundle.FILE_LIMIT)

    def test_input_limits_links_and_directories_do_not_trigger_recursive_reads(self):
        screenshot = self.file("view.png", png())
        other = self.root / "copy.png"
        os.link(screenshot, other)
        with self.assertRaises(ValueError):
            bundle.write_bundle(self.output, report(), [other])
        other.unlink()
        folder = self.root / "folder.json"
        folder.mkdir()
        with self.assertRaises(ValueError):
            bundle.write_bundle(self.output, report(), [folder])
        with self.assertRaises(ValueError):
            bundle.write_bundle(self.output, report(), [screenshot] * (bundle.MAX_FILES + 1))
        with patch.object(bundle, "FILE_LIMIT", 20), self.assertRaises(ValueError):
            bundle.write_bundle(self.output, report(), [screenshot])

    @unittest.skipUnless(os.name == "posix", "symlink creation privileges vary on Windows")
    def test_symbolic_links_are_rejected_in_both_input_and_output_components(self):
        real = self.root / "images"
        real.mkdir()
        screenshot = self.file("images/view.png", png())
        alias = self.root / "link.png"
        alias.symlink_to(screenshot)
        through = self.root / "through"
        through.symlink_to(real, target_is_directory=True)
        for path in (alias, through / "view.png"):
            with self.assertRaises(ValueError):
                bundle.write_bundle(self.output, report(), [path])
        with self.assertRaises(ValueError):
            bundle.write_bundle(through / "out.zip", report(), [])
        self.assertFalse((real / "out.zip").exists())

    def test_verifier_rejects_tampering_paths_extras_and_rehashed_page_injection(self):
        bundle.write_bundle(self.output, report(), [])
        with zipfile.ZipFile(self.output) as archive:
            files = {name: archive.read(name) for name in archive.namelist()}
        for name in ("../file", "/abs", "C:/abs", "assets/../x", "script.js", "assets/01.png"):
            with self.subTest(name=name), self.assertRaises(ValueError):
                bundle.verify_bundle(self.file("bad.zip", bundle._archive({**files, name: b"extra"})))
        for malformed in (self.output.read_bytes() + b"hidden", b"not a zip"):
            with self.assertRaises(ValueError):
                bundle.verify_bundle(self.file("bad.zip", malformed))
        files["index.html"] += b"<script>alert(1)</script>"
        with self.assertRaisesRegex(ValueError, "checksum"):
            bundle.verify_bundle(self.file("bad.zip", bundle._archive(files)))
        del files["SHA256SUMS"]
        files["SHA256SUMS"] = bundle._manifest(files)
        with self.assertRaisesRegex(ValueError, "does not match"):
            bundle.verify_bundle(self.file("bad.zip", bundle._archive(files)))


if __name__ == "__main__":
    unittest.main()
