"""Cold offline SDK consumption. Fixtures are not runnable or release evidence."""

import contextlib
import hashlib
from importlib.util import module_from_spec, spec_from_file_location
import io
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import sys
import tarfile
import tempfile
import textwrap
import unittest
from unittest.mock import patch

RELEASE = Path(__file__).resolve().parent / "release"
spec = spec_from_file_location("fetch_media_sdk", RELEASE / "fetch-media-sdk.py")
sdk = module_from_spec(spec)
spec.loader.exec_module(sdk)
candidate_digest = runpy.run_path(str(RELEASE / "check-release-gate.py"))["candidate_digest"]


class CandidateConsumptionTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.candidate = self.root / "candidate"
        self.assets = self.candidate / "media-sdk-release"
        self.assets.mkdir(parents=True)
        self.lock = self.assets / sdk.PREBUILT_LOCK.name
        self.output = self.root / "local-sdk"
        for target in sdk.TARGETS:
            self.archive(target)
        self.pin()

    def archive(self, target="macos-arm64", *, fault=""):
        windows = target.startswith("windows")
        sources = json.loads(sdk.SOURCES_LOCK.read_text(encoding="utf-8"))
        if windows:
            pe = b"MZ" + bytes(58) + b"\x40\0\0\0PE\0\0\x64\x86"
            files = {"bin/libmpv-2.dll": pe, "lib/mpv.lib": b"import library"}
        else:
            cpu = 12 if target == "macos-arm64" and fault != "architecture" else 7
            body = b"\xcf\xfa\xed\xfe" + bytes([cpu, 0, 0, 1])
            files = {"lib/libmpv.2.dylib": body, "lib/libmpv.dylib": body}
        files["include/mpv/client.h"] = b"header"
        windows_only = {"shaderc", "spirv-cross", "spirv-headers", "spirv-tools",
                        "glslang", "llvm-mingw", "mingw-w64", "llvm-runtime"}
        manifest = {
            "schema": 1, "target": "macos-x86_64" if fault == "target" else target,
            "source_date_epoch": sources["source_date_epoch"],
            "sources": {k: v for k, v in sources["sources"].items() if windows or k not in windows_only},
            "ffmpeg": {"gpl": False, "version3": False, "nonfree": False, "chromaprint": False, "shared": True},
            "mpv": {"gpl": False, "cplayer": False, "libmpv": True, "d3d11": windows},
            "files": {path: hashlib.sha256(data).hexdigest() for path, data in files.items()},
        }
        if fault == "sources":
            del manifest["sources"]["mpv"]
        if fault == "lock":
            sources["source_date_epoch"] += 1
        if fault == "changed":
            files["include/mpv/client.h"] = b"changed"
        if fault == "extra":
            files["lib/extra"] = b"untracked"
        if fault == "missing":
            del files["include/mpv/client.h"]
        if fault == "license":
            manifest["ffmpeg"]["gpl"] = True
        payload = {"prefix/" + path: data for path, data in files.items()}
        payload.update({
            "compliance/build-manifest.json": json.dumps(manifest).encode(),
            "compliance/sources.lock.json": json.dumps(sources).encode(),
            "compliance/NOTICES.txt": b"fixture",
            "compliance/corresponding-source.tar.gz": b"fixture",
        })
        if fault == "traversal":
            payload["prefix/../../escape"] = b"x"
        if fault == "incomplete":
            del payload["compliance/corresponding-source.tar.gz"]
        with tarfile.open(self.assets / f"media-sdk-{target}.tar.gz", "w:gz") as tar:
            directory = tarfile.TarInfo("media-sdk/prefix/include")
            directory.type = tarfile.DIRTYPE
            tar.addfile(directory)
            for name, data in payload.items():
                member = tarfile.TarInfo("media-sdk/" + name)
                if name == "prefix/lib/libmpv.dylib":
                    member.type = tarfile.SYMTYPE
                    member.linkname = "libmpv.2.dylib" if fault != "link" else "../../../escape"
                    tar.addfile(member)
                else:
                    member.size = len(data)
                    tar.addfile(member, io.BytesIO(data))
                    if fault == "duplicate" and name == "compliance/build-manifest.json":
                        tar.addfile(member, io.BytesIO(data))

    def pin(self, **changes):
        lock = sdk.build_lock_document("media-sdk-vunpublished", "Alpenl/iris", self.assets)
        self.lock.write_text(json.dumps(lock | changes), encoding="utf-8")

    def consume(self, *, target="macos-arm64", digest=None):
        errors = io.StringIO()
        with (patch.object(sdk.urllib.request, "build_opener", side_effect=AssertionError("network")),
              patch.object(sdk, "fetch_prebuilt", side_effect=AssertionError("published cache")),
              contextlib.redirect_stderr(errors), contextlib.redirect_stdout(io.StringIO())):
            result = sdk.main(["consume-candidate", "--candidate-dir", str(self.candidate),
                               "--digest", digest or candidate_digest(self.candidate), "--target", target,
                               "--output", str(self.output)])
        return result, errors.getvalue()

    def reject(self, reason, **kwargs):
        status, error = self.consume(**kwargs)
        self.assertNotEqual(status, 0, error)
        self.assertIn(reason, error)
        self.assertFalse(self.output.exists())
        self.assertEqual(list(self.root.iterdir()), [self.candidate])

    def test_cold_read_uses_only_candidate_and_preserves_original(self):
        digest = candidate_digest(self.candidate)
        for target in sdk.TARGETS:
            with self.subTest(target=target):
                self.output = self.root / target
                self.assertEqual(self.consume(target=target, digest=digest), (0, ""))
                self.assertEqual((self.output / "prefix/include/mpv/client.h").read_bytes(), b"header")
                evidence = self.output / "compliance"
                self.assertEqual(json.loads((evidence / "build-manifest.json").read_bytes())["target"], target)
                self.assertTrue((evidence / "sources.lock.json").is_file())
                self.assertFalse((evidence / "corresponding-source.tar.gz").exists())
                self.assertEqual(candidate_digest(self.candidate), digest)

    def consume_pinned(self, target, *, archive=None):
        with (patch.object(sdk, "PREBUILT_LOCK", self.lock),
              patch.object(sdk.urllib.request, "build_opener", side_effect=AssertionError("network")),
              contextlib.redirect_stdout(io.StringIO()),
              contextlib.redirect_stderr(io.StringIO())):
            return sdk.main(["consume-pinned", "--archive",
                             str(archive or self.assets / f"media-sdk-{target}.tar.gz"),
                             "--target", target, "--output", str(self.output)])

    def test_package_inputs_keep_notices_and_corresponding_source(self):
        for target in sdk.TARGETS:
            with self.subTest(target=target):
                self.output = self.root / target
                self.assertEqual(self.consume_pinned(target), 0)
                for evidence in ("NOTICES.txt", "corresponding-source.tar.gz"):
                    self.assertEqual((self.output / "compliance" / evidence).read_bytes(), b"fixture")
                self.assertEqual(self.consume_pinned(target), 1)
                self.assertTrue((self.output / "prefix/include/mpv/client.h").is_file())

    def test_pinned_package_requires_exact_fresh_archive_and_valid_target(self):
        target = "macos-arm64"
        self.assertEqual(self.consume_pinned(target, archive=self.assets / "media-sdk-macos-x86_64.tar.gz"), 1)
        self.pin(sources_lock_sha256="0" * 64)
        self.assertEqual(self.consume_pinned(target), 1)
        self.assertFalse(self.output.exists())
        for fault in ("changed", "architecture", "traversal", "incomplete", "duplicate", "license"):
            with self.subTest(fault=fault):
                self.archive(target, fault=fault)
                self.pin()
                self.assertEqual(self.consume_pinned(target), 1)
                self.assertFalse(self.output.exists())

    def test_workflow_gates_publication_on_every_native_consumer(self):
        workflow = (sdk.ROOT / ".github/workflows/media-sdk-release.yml").read_text(encoding="utf-8")
        before, publish = workflow.split("\n  publish:\n", 1)
        source = (sdk.ROOT / ".github/workflows/media-sdk.yml").read_text(encoding="utf-8")
        self.assertIn("inputs.force_source_build && format('-attempt-{0}', github.run_attempt)", source)
        self.assertIn("force_source_build: true", before)
        self.assertIn("pattern: media-sdk-*-attempt-${{ github.run_attempt }}", before)
        self.assertIn("media-sdk-${target}-attempt-${GITHUB_RUN_ATTEMPT}/media-sdk.tar.gz", before)
        self.assertIn("\n  consume:\n", before)
        consume = before.split("\n  consume:\n", 1)[1]
        self.assertIn("needs: candidate", consume)
        self.assertEqual(dict(re.findall(r"- target: (\S+)\s+runner: (\S+)", consume)),
                         {"macos-arm64": "macos-15", "macos-x86_64": "macos-15-intel",
                          "windows-x86_64": "windows-2025"})
        self.assertIn("runs-on: ${{ matrix.runner }}", consume)
        self.assertIn("persist-credentials: false", consume)
        self.assertIn("name: media-sdk-candidate-${{ github.run_attempt }}", consume)
        self.assertIn("DIGEST: ${{ needs.candidate.outputs.digest }}", consume)
        self.assertIn("TARGET: ${{ matrix.target }}", consume)
        for forbidden in ("if:", "continue-on-error:", "permissions:", "environment:", "secrets.",
                          "github.token", "run-id:", "actions/cache", "pattern:", "publish_release"):
            self.assertNotIn(forbidden, consume)
        self.assertIn("needs: [resolve, candidate, consume]", publish)
        self.assertIn("if: github.event_name == 'workflow_dispatch' && inputs.publish_release "
                      "&& needs.consume.result == 'success'", publish)

    @unittest.skipUnless(os.name == "posix", "workflow shell exercise requires POSIX bash")
    def test_workflow_consumes_before_runtime_and_propagates_both_failures(self):
        workflow = (sdk.ROOT / ".github/workflows/media-sdk-release.yml").read_text(encoding="utf-8")
        job = workflow.split("\n  consume:\n", 1)[1].split("\n  publish:\n", 1)[0]
        script = textwrap.dedent(job.split("run: |\n", 1)[1])
        # Run the real offline consumer. Never load a synthetic binary in the runtime step.
        shim = r"""
        python() {
          if [[ "$2" == scripts/release/verify-media.py ]]; then
            printf '%s\n' "$@" > "$RUNNER_TEMP/runtime"
            return "$RUNTIME_EXIT"
          fi
          "$INTERPRETER" "$@"
        }
        """
        digest = candidate_digest(self.candidate)
        for target, supplied, verification, expected in (
            ("macos-arm64", "0" * 64, 0, 1), ("macos-x86_64", digest, 7, 7),
            ("windows-x86_64", digest, 0, 0),
        ):
            with self.subTest(target=target), tempfile.TemporaryDirectory() as work:
                root = Path(work)
                shutil.copytree(self.candidate, root / "candidate")
                windows = target == "windows-x86_64"
                env = dict(PATH=os.environ["PATH"], INTERPRETER=sys.executable, TARGET=target,
                           RUNNER_TEMP=work, RUNNER_OS="Windows" if windows else "macOS",
                           DIGEST=supplied, RUNTIME_EXIT=str(verification))
                run = subprocess.run(["bash", "-c", shim + script], cwd=sdk.ROOT, env=env,
                                     text=True, capture_output=True)
                self.assertEqual(run.returncode, expected, run.stderr)
                runtime = root / "runtime"
                if supplied != digest:
                    self.assertIn("digest", run.stderr)
                    self.assertFalse(runtime.exists())
                    continue
                args = runtime.read_text(encoding="utf-8").splitlines()
                staged = Path(args[args.index("--sdk") + 1])
                manifest = json.loads((staged / "compliance/build-manifest.json").read_bytes())
                self.assertEqual(manifest["target"], target)
                self.assertEqual(args[args.index("--ao") + 1], "null")
                self.assertEqual("--stage-test-dir" in args, not windows)

    def test_other_run_even_with_valid_lock_and_archive(self):
        expected = candidate_digest(self.candidate)
        (self.candidate / "release-notes.md").write_text("other run", encoding="utf-8")
        self.reject("digest", digest=expected)

    def test_missing_sibling_target_reports_the_missing_archive(self):
        digest = candidate_digest(self.candidate)
        (self.assets / "media-sdk-windows-x86_64.tar.gz").unlink()
        self.reject("windows-x86_64", digest=digest)

    def test_published_cache_path_is_reserved_even_when_cold(self):
        self.output = self.root / "media-sdk.tar.gz"
        self.reject("fresh SDK directory")

    def test_wrong_outer_pin_missing_archive_and_stale_recipe(self):
        lock = json.loads(self.lock.read_bytes())
        del lock["targets"]["macos-arm64"]
        self.pin(targets=lock["targets"])
        self.reject("no prebuilt pin")
        self.pin(build_media_sha256="0" * 64)
        self.reject("build-media.py")
        self.pin(sources_lock_sha256="0" * 64)
        self.reject("sources.lock.json")
        self.pin()
        archive = self.assets / "media-sdk-macos-arm64.tar.gz"
        archive.write_bytes(b"different")
        self.reject("macos-arm64")
        archive.unlink()
        self.reject("macos-arm64")

    def test_manifest_cannot_relabel_or_hide_actual_files_even_when_relocked(self):
        for fault, reason in (("target", "target"), ("architecture", "architecture"),
                              ("sources", "sources"), ("lock", "sources"), ("license", "license"),
                              ("extra", "files"), ("missing", "files"), ("changed", "files"),
                              ("incomplete", "corresponding-source.tar.gz")):
            with self.subTest(fault=fault):
                self.archive(fault=fault)
                self.pin()
                self.reject(reason)

    def test_malformed_archive_never_leaves_partial_output(self):
        for fault in ("traversal", "link", "duplicate"):
            with self.subTest(fault=fault):
                self.archive(fault=fault)
                self.pin()
                self.reject("archive")

    def test_existing_output_and_candidate_subdirectory_are_not_writable(self):
        self.output.mkdir()
        marker = self.output / "keep"
        marker.write_text("unchanged", encoding="utf-8")
        self.assertNotEqual(self.consume()[0], 0)
        self.assertEqual(marker.read_bytes(), b"unchanged")
        self.output = self.assets / "sdk"
        self.assertNotEqual(self.consume()[0], 0)
        self.assertFalse(self.output.exists())


if __name__ == "__main__":
    unittest.main()
