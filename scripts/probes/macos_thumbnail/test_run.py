"""Offline contract tests for scripts/probes/macos_thumbnail/run.py (IR-148)."""
import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location("_iris_macos_thumbnail", Path(__file__).with_name("run.py"))
THUMB = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(THUMB)


class MacosThumbnailProbeTests(unittest.TestCase):
    def test_stage_payload_receives_pdf_worker_and_finally_isolates_cleanup_failures(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            sdk = root / "sdk"
            (sdk / "compliance").mkdir(parents=True)
            (sdk / "compliance/build-manifest.json").write_text(
                json.dumps({"target": "macos-arm64"}), encoding="utf-8"
            )
            work = root / "work"
            work.mkdir()

            staged_pdf_workers = []
            cleanup_calls = []

            def fake_run(*args, **kwargs):
                if args[0] == "rustc" and "-o" in args:
                    out = Path(args[args.index("-o") + 1])
                    out.parent.mkdir(parents=True, exist_ok=True)
                    out.write_bytes(b"\xcf\xfa\xed\xfe" + out.name.encode("utf-8"))
                elif args[0] == "swiftc" and "-o" in args:
                    Path(args[args.index("-o") + 1]).write_bytes(b"swift")
                elif args[0] == THUMB.LSREGISTER and args[1] == "-f":
                    raise RuntimeError("stop after staging to exercise finally cleanup")

            def fake_check_output(args, **kwargs):
                if args[:3] == ["git", "--no-replace-objects", "show"]:
                    return f'pub const ID: &str = "{THUMB.thumbnails.IDENTIFIER}";\n'
                if args[0] == "pluginkit":
                    return args[-1]
                raise AssertionError(f"unexpected check_output: {args}")

            real_stage_payload = THUMB.package.stage_payload

            def spy_stage_payload(payload, built, windows, version, updater=None, pdf_worker=None):
                staged_pdf_workers.append(pdf_worker)
                return real_stage_payload(payload, built, windows, version, updater=updater, pdf_worker=pdf_worker)

            def fake_subprocess_run(args, **kwargs):
                cleanup_calls.append(list(args))
                if args[:2] == ["pluginkit", "-e"]:
                    # Simulate non-zero / OS failure in the first cleanup step:
                    # subsequent pluginkit -r and lsregister -u MUST still execute.
                    raise OSError("pluginkit unavailable")
                return subprocess.CompletedProcess(args, 0)

            with (
                patch.object(THUMB, "run", side_effect=fake_run),
                patch.object(THUMB.subprocess, "check_output", side_effect=fake_check_output),
                patch.object(THUMB.subprocess, "run", side_effect=fake_subprocess_run),
                patch.object(THUMB.thumbnails, "macos"),
                patch.object(THUMB.thumbnails, "stage"),
                patch.object(THUMB.thumbnails, "check_frameworks"),
                patch.object(THUMB.package, "stage_payload", side_effect=spy_stage_payload),
                patch.object(THUMB.package, "mac_dependencies", return_value=[]),
                patch.object(THUMB.package, "sign_payload"),
                self.assertRaisesRegex(RuntimeError, "stop after staging"),
            ):
                THUMB.probe(sdk, work)

            self.assertEqual(len(staged_pdf_workers), 1)
            self.assertIsNotNone(staged_pdf_workers[0])
            self.assertEqual(staged_pdf_workers[0].name, "iris-pdf-worker")
            app = work / "Thumbnail Test.app"
            self.assertTrue((app / "Contents/MacOS/iris-pdf-worker").is_file())
            self.assertTrue((app / "Contents/Resources/iris-pdf-worker.sha256").is_file())

            # Verify finally cleanup continued through pluginkit -r and lsregister -u even after OSError.
            self.assertTrue(any(call[:2] == ["pluginkit", "-e"] for call in cleanup_calls), cleanup_calls)
            self.assertTrue(any(call[:2] == ["pluginkit", "-r"] for call in cleanup_calls), cleanup_calls)
            self.assertTrue(
                any(call[:2] == [THUMB.LSREGISTER, "-u"] for call in cleanup_calls), cleanup_calls
            )


if __name__ == "__main__":
    unittest.main()
