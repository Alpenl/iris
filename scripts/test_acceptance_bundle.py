"""End-to-end export and verification with synthetic screenshots and offline receipts."""
import hashlib
import json
import os
from pathlib import Path, PureWindowsPath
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
            "folder-skips": {"status": "passed", "summary": "Checked", "build_mode": "debug",
                             "source_commit": "a" * 40,
                             "executable_sha256": "b" * 64, "result_sha256": "c" * 64},
            "ignored-tests": {"status": "not_run", "summary": "No run recorded"},
            "updater": {"status": "invalid", "summary": "<script>alert(1)</script>",
                        "command": "unsafe-shell", "log": "private-home"},
        },
        "matrix": {"A01": {"title": "Plugin coverage", "status": "partial", "records": ["ignored-tests"]}},
        "history": [{"status": "historical", "source_commit": "d" * 40, "path": "/private-home/test"}],
    }


def ci_report():
    data = report()
    data.update(ci_verified=True, run_id="1234", run_attempt="2")
    data["records"]["folder-skips"].update(source_dirty=False, version="0.0.35", platform="macos",
                                           arch="arm64", run_id="1234", run_attempt="2")
    return data


def png(width=1, height=1, data=b"\0\xff\0\0", private=True, trailing=b""):
    def chunk(kind, content):
        return len(content).to_bytes(4, "big") + kind + content + zlib.crc32(kind + content).to_bytes(4, "big")

    return (bundle.PNG + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
            + (chunk(b"tEXt", b"Author\0private-home") if private else b"")
            + chunk(b"IDAT", zlib.compress(data) + trailing) + chunk(b"IEND", b""))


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

    def test_success_from_a_different_attempt_or_platform_cannot_enter_the_bundle(self):
        for key, value in (("run_id", "1235"), ("run_attempt", "1"), ("source_dirty", True),
                           ("arch", "x86_64"), ("platform", "windows"), ("version", "0.0.36")):
            data = ci_report()
            data["records"]["folder-skips"][key] = value
            with self.subTest(field=key), self.assertRaises(ValueError):
                bundle._package(data, [])

    def test_resealed_summary_cannot_move_results_to_a_later_attempt(self):
        files = bundle._package(ci_report(), [])
        data = json.loads(files["report.json"])
        data["run_attempt"] = "3"
        files["report.json"] = bundle._json(data)
        files["index.html"] = bundle._html(data)
        del files["SHA256SUMS"]
        files["SHA256SUMS"] = bundle._manifest(files)
        with self.assertRaises(ValueError):
            bundle.verify_bundle(self.file("relabelled.zip", bundle._archive(files)))

    def test_original_sources_survive_round_trip_without_filling_in_missing_attempts(self):
        data = ci_report()
        bundle.write_bundle(self.output, data, [])
        row = bundle.verify_bundle(self.output)["records"]["folder-skips"]
        for key in ("version", "platform", "arch", "run_id", "run_attempt", "source_dirty"):
            self.assertEqual(row[key], data[key])
        del data["records"]["folder-skips"]["run_attempt"]
        partial = self.root / "partial.zip"
        bundle.write_bundle(partial, data, [])
        self.assertNotIn("run_attempt", bundle.verify_bundle(partial)["records"]["folder-skips"])
        with zipfile.ZipFile(partial) as archive:
            self.assertIn("尝试 未核对", archive.read("index.html").decode())
        before = partial.read_bytes()
        bundle.verify_bundle(partial)
        self.assertEqual(partial.read_bytes(), before)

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

    def test_mixed_runtime_and_devtools_receipts_keep_both_binary_identities(self):
        data = capture("a", 25)
        data["binaries"]["devtools"] = dict(data["binaries"]["runtime"], build="debug", sha256="d" * 64)
        data["samples"]["photo"] = [{"offset_ns": i, "values": {"photo.flip_ms": 1}} for i in (3, 4)]
        data["fixtures"]["photo"] = {"source": "/private-home/secret.jpg"}
        data["metrics"] = performance.metrics(data)
        data["receipt_sha256"] = performance.receipt_digest(data)
        bundle.write_bundle(self.output, report(), [self.file("combined.json", data)])
        item = bundle.verify_bundle(self.output)["attachments"][0]
        self.assertEqual(item["binaries"]["devtools"], {"build_mode": "debug", "executable_sha256": "d" * 64})
        self.assertEqual(item["binaries"]["runtime"]["executable_sha256"], "a" * 64)
        self.assertNotIn(b"private-home", self.output.read_bytes())
        data["binaries"]["devtools"]["source_commit"] = "e" * 40
        data["receipt_sha256"] = performance.receipt_digest(data)
        with self.assertRaises(ValueError):
            bundle.write_bundle(self.root / "mixed.zip", report(), [self.file("mixed.json", data)])

    def test_photo_comparisons_match_producer_and_redact_invalid_devtools_replies(self):
        if __package__:
            from . import test_bench_photo as fixtures
        else:
            import test_bench_photo as fixtures
        # Reuse the actual benchmark writer with its offline scripted window.
        session = fixtures.Receipts()
        self.addCleanup(session.doCleanups)
        session.setUp()
        session.fault = "fallback"
        before = session.capture("baseline")
        session.fault = None
        after = session.capture("candidate")
        bundle.write_bundle(self.output, report(), [self.file("fallback.json", before),
                                                    self.file("screen.png", png()),
                                                    self.file("native.json", after)])
        result = bundle.verify_bundle(self.output)
        comparison, = result["performance"]
        self.assertEqual(comparison["metrics"], fixtures.bench.compare(before, after)["metrics"])
        self.assertEqual(comparison["before"], before["receipt_sha256"])
        self.assertEqual(comparison["after"], after["receipt_sha256"])
        for run, item in zip((before, after), result["attachments"][::2], strict=True):
            self.assertEqual(item["outputs"], fixtures.bench.quality(run))
            self.assertEqual(item["harness_commit"], run["harness"]["commit"])
        for key, value in (("photo_native", "false"), ("photo_target_index", "private-home")):
            row = after["samples"][0]["rows"][1]
            state = row["keys"][0]["state"] if key == "photo_target_index" else row["checks"][-1]["state"]
            with patch.dict(state, {key: value}):
                after["receipt_sha256"] = performance.receipt_digest(after)
                with self.assertRaises(ValueError) as err:
                    bundle.write_bundle(self.root / "invalid.zip", report(), [self.file("false.json", after)])
                self.assertNotIn("private-home", str(err.exception))

    def test_directory_size_survives_redaction_and_limits_comparisons(self):
        if __package__:
            from . import test_bench_photo as fixtures
        else:
            import test_bench_photo as fixtures
        session = fixtures.Receipts()
        self.addCleanup(session.doCleanups)
        session.setUp()
        session.directory_size = 20
        runs = [self.file(f"{name}.json", session.capture(name)) for name in ("before", "after")]
        bundle.write_bundle(self.output, report(), runs)
        result = bundle.verify_bundle(self.output)
        first, second = result["attachments"]
        self.assertEqual(first["directory_size"], 20)
        with zipfile.ZipFile(self.output) as archive:
            page = archive.read("index.html").decode()
            self.assertIn("目录翻页测试 · 20 项", page)
            self.assertNotIn("card-00.jpg", page)
        self.assertIn(first["capture"], ("desktop-rectangle", "own-window"))
        with patch.dict(second, capture="own-window-sck"), self.assertRaisesRegex(ValueError, "Mismatched snapshot"):
            bundle._verify_comparisons(result)
        with patch.dict(first, capture="private-home"), self.assertRaisesRegex(ValueError, "Unknown snapshot"):
            bundle._verify_comparisons(result)
        with patch.dict(second, directory_size=8192), self.assertRaisesRegex(ValueError, "Mismatched photo workload"):
            bundle._verify_comparisons(result)
        for size in (20.0, 32, "private-home"):
            with patch.dict(first, directory_size=size), self.assertRaisesRegex(ValueError, "directory workload"):
                bundle._verify_comparisons(result)

    def test_photo_failures_keep_steps_and_window_policy_but_drop_free_text(self):
        if __package__:
            from . import test_bench_photo as fixtures
        else:
            import test_bench_photo as fixtures
        session = fixtures.Receipts()
        self.addCleanup(session.doCleanups)
        session.setUp()
        session.fault = "stale"
        failed = session.capture("timeout", failed=True)
        failed["samples"][0]["error"] = "TimeoutError /private-home/secret"
        failed["receipt_sha256"] = performance.receipt_digest(failed)
        session.fault = None
        current = session.capture("current")
        bundle.write_bundle(self.output, report(), [self.file("failed.json", failed), self.file("cur.json", current)])
        result = bundle.verify_bundle(self.output)
        item = result["attachments"][0]
        self.assertEqual(item["window_policy"], "focus-and-pin")
        self.assertEqual(len(item["failed_samples"]), 2)
        failure = item["failed_samples"][0]
        self.assertEqual(failure, dict(format="jpg", run=1, phase="response", step=1,
                                       checks=len(failed["samples"][0]["rows"][0]["checks"]),
                                       captures=5, path_match=True, visibility="occluded", error="TimeoutError"))
        self.assertNotIn("private-home", json.dumps(result))
        self.assertTrue(all(m["reason"] == "incomplete capture" for m in result["performance"][0]["metrics"].values()))
        old = session.capture("old")
        del old["window_policy"]
        for sample in old["samples"]:
            del sample["top_before"], sample["top_at_start"]
        old["receipt_sha256"] = performance.receipt_digest(old)
        with self.assertRaises(ValueError):
            bundle.write_bundle(self.root / "mixed.zip", report(),
                                [self.file("old.json", old), self.file("cur.json", current)])

    def test_large_raw_runs_are_projected_within_the_total_input_and_member_limits(self):
        large = self.file("large.json", json.dumps(capture("a", 22)).encode() + b" " * (1 << 16))
        with patch.object(bundle, "FILE_LIMIT", 1 << 15):
            bundle.write_bundle(self.output, report(), [large])
            self.assertEqual(bundle.verify_bundle(self.output)["attachments"][0]["kind"], "performance")
        self.assertLess(self.output.stat().st_size, large.stat().st_size)
        with patch.object(bundle, "TOTAL_LIMIT", large.stat().st_size * 2 - 1), self.assertRaises(ValueError):
            bundle.write_bundle(self.root / "too-much.zip", report(), [large, large])
        with patch.object(bundle, "FILE_LIMIT", 512), self.assertRaises(ValueError):
            bundle.write_bundle(self.root / "too-large.zip", report(), [large])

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

    def test_compressed_pixel_lengths_are_exact_even_inside_a_valid_container(self):
        original = jpeg()
        samples = (("png", png(trailing=zlib.compress(b"private-home"))),
                   ("jpg", original[:-2] + b"private-home" + original[-2:]),
                   ("jpg", original[:-3] + b"\0\xff\xd9"),
                   ("jpg", original[:-3] + b"\xff\xd9"),
                   ("jpg", original[:-2] + b"\xff\xd0?\xff\xd9"))
        for ext, content in samples:
            with self.subTest(ext=ext, length=len(content)), self.assertRaises(ValueError):
                bundle.write_bundle(self.output, report(), [self.file("screen." + ext, content)])
        self.assertFalse(self.output.exists())
        # Two 8x8 units, with a mandatory restart marker between them.
        frame = original.replace(b"\x08\0\x01\0\x01\x01\x01\x11\0", b"\x08\0\x01\0\x09\x01\x01\x11\0")
        frame = frame.replace(b"\xff\xda", b"\xff\xdd\0\x04\0\x01\xff\xda")
        frame = frame[:-2] + b"\xff\xd0?\xff\xd9"
        bundle.write_bundle(self.output, report(), [self.file("restart.jpg", frame)])
        self.assertNotIn(b"private-home", self.output.read_bytes())

    def test_windows_alternate_streams_are_rejected_before_reading_or_creating_files(self):
        with patch.object(os, "name", "nt"):
            for path in (r"C:\proof\existing.txt:photo.png", r"folder:archive.zip"):
                with self.assertRaisesRegex(ValueError, "alternate data streams"):
                    bundle._check_path(PureWindowsPath(path))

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

    def test_resealed_commands_untrusted_passes_and_wrong_benchmark_pairs_are_rejected(self):
        inputs = [self.file("a.json", capture("a", 23)), self.file("b.json", capture("b", 32))]
        files = bundle._package(report(), inputs)
        original = files["report.json"]
        for key in ("command", "commit", "dirty", "ci", "receipt", "delta"):
            data = json.loads(original)
            record = data["records"]["folder-skips"]
            comparison, = data["performance"]
            if key == "command":
                record["command"] = "untrusted command"
            elif key == "commit":
                record["source_commit"] = "f" * 40
            elif key == "dirty":
                data["source_dirty"] = True
            elif key == "ci":
                data["ci_verified"] = False
            elif key == "receipt":
                comparison["before"] = comparison["after"]
            else:
                comparison["metrics"]["runtime.wall_ms"]["delta"]["p50"] = -9
            files["report.json"] = bundle._json(data)
            files["index.html"] = bundle._html(data)
            del files["SHA256SUMS"]
            files["SHA256SUMS"] = bundle._manifest(files)
            with self.subTest(key=key), self.assertRaises(ValueError):
                bundle.verify_bundle(self.file("forged.zip", bundle._archive(files)))

    def test_verifier_bounds_directory_before_parsing_and_rejects_deflated_archives(self):
        extra = self.file("many.zip", bundle._archive({str(i): b"" for i in range(100)}))
        with patch.object(zipfile, "ZipFile", side_effect=AssertionError), self.assertRaises(ValueError):
            bundle.verify_bundle(extra)
        with zipfile.ZipFile(extra, "w", compression=zipfile.ZIP_DEFLATED) as compressed:
            compressed.writestr("report.json", b" " * (1 << 20))
        with self.assertRaises(ValueError):
            bundle.verify_bundle(extra)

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
