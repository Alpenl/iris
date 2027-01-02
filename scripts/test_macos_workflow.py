"""Exercise release workflow inputs and macOS notes with synthetic metadata."""

from contextlib import nullcontext
import hashlib
from itertools import takewhile
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import textwrap
import tomllib
from types import SimpleNamespace
import unittest
from unittest.mock import patch

ROOT = str(Path(__file__).resolve().parents[1])
if ROOT not in sys.path:
    sys.path.insert(0, ROOT)

from scripts.release import package
from scripts.release.release_notes import macos_local_note


class MacSigningNoteTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.downloads = Path(directory.name)
        self.version = "0.0.7"
        self.pin = "ab" * 32

    def packages(self, pin, **intel_zip_overrides):
        for target in ("macos-arm64", "macos-x86_64"):
            stem = f"Iris-{self.version}-{target}"
            folder = self.downloads / f"{stem}-local"
            folder.mkdir(exist_ok=True)
            sums = []
            identity = (SimpleNamespace(sha256=pin, signer=lambda: nullcontext(("stub", "keychain")))
                        if pin else None)
            # Preserve the real producer/reader contract. Only the OS signing tools are replaced.
            entitlements = (package.ROOT / "Resources/Iris.entitlements").read_text(encoding="utf-8")
            with patch.object(package, "run", return_value=entitlements), patch.object(package, "verify_macos_signature"):
                record = package.sign_payload(folder, folder / "iris", folder, folder, {},
                                              package.RUST_TARGETS[target], "local", self.version,
                                              False, folder, continuity=identity)
            for ext in ("dmg", "zip"):
                binary = f"{stem}.{ext}"
                payload = binary.encode()
                (folder / binary).write_bytes(payload)
                digest = hashlib.sha256(payload).hexdigest()
                sums.append(f"{digest}  {binary}\n")
                manifest = {**record, "binary_sha256": digest, "media_build": {"target": target}}
                if target == "macos-x86_64" and ext == "zip":
                    manifest.update(intel_zip_overrides)
                path = folder / f"{binary}.build-manifest.json"
                path.write_bytes(json.dumps(manifest).encode())
                sums.append(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n")
            (folder / "SHA256SUMS").write_text("".join(sums), encoding="utf-8")

    def test_note_requires_the_expected_identity(self):
        self.packages("")
        self.assertIn("临时签名", macos_local_note(self.version, self.downloads, ""))
        with self.assertRaises(ValueError):
            macos_local_note(self.version, self.downloads, self.pin)
        self.packages(self.pin)
        self.assertIn("固定自签证书", macos_local_note(self.version, self.downloads, self.pin.upper()))
        for pin in ("", "ab", "cd" * 32):
            with self.subTest(pin=pin), self.assertRaises(ValueError):
                macos_local_note(self.version, self.downloads, pin)

    def test_rejects_unverified_manifest(self):
        self.packages(self.pin)
        sums = next(self.downloads.glob("*/SHA256SUMS"))
        lines = [line for line in sums.read_text(encoding="utf-8").splitlines() if not line.endswith(".json")]
        sums.write_text("\n".join(lines), encoding="utf-8")
        with self.assertRaises(ValueError):
            macos_local_note(self.version, self.downloads, self.pin)

    def test_one_inconsistent_package_stops_publication(self):
        for fields in ({"target": "macos-x86_64"}, {"target": "aarch64-apple-darwin"},
                       {"signing_certificate_sha256": "cd" * 32}, {"signing_certificate_sha256": None},
                       {"signing": "ad-hoc-local-not-developer-id"}, {"binary_sha256": "aa" * 32},
                       {"version": "0.0.6"}, {"notarization": "accepted-and-stapled"}):
            self.packages(self.pin, **fields)
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                macos_local_note(self.version, self.downloads, self.pin)

    def test_modified_manifest_is_rejected_even_if_it_claims_the_expected_identity(self):
        self.packages(self.pin)
        path = next(self.downloads.glob("*/*.build-manifest.json"))
        path.write_bytes(path.read_bytes() + b" ")
        with self.assertRaisesRegex(ValueError, "manifest digest"):
            macos_local_note(self.version, self.downloads, self.pin)


@unittest.skipUnless(os.name == "posix", "release metadata runs on Ubuntu under bash")
class WorkflowMetadataTests(unittest.TestCase):
    def workflow_script(self, name, marker):
        workflow = (package.ROOT / f".github/workflows/{name}.yml").read_text(encoding="utf-8")
        lines = workflow.split(marker, 1)[1].split("run: |", 1)[1].splitlines(keepends=True)
        return textwrap.dedent("".join(takewhile(lambda line: not line.strip() or line.startswith(" " * 10), lines)))

    def test_signed_candidates_stop_before_checks_if_any_signing_group_is_missing(self):
        script = self.workflow_script("release-build", "name: Enforce release gate")
        complete = dict(HAS_WINDOWS="true", HAS_MAC="true", HAS_NOTARY="true", HAS_UPDATE_KEY="true")
        for key in complete:
            with self.subTest(missing=key):
                run = subprocess.run(["bash", "-c", script], env={**complete, key: "false"},
                                     capture_output=True, text=True)
                self.assertNotEqual(run.returncode, 0)
                self.assertIn("Signed candidates require", run.stderr)

    def test_sdk_dry_runs_and_wrong_publish_refs(self):
        version = tomllib.loads((package.ROOT / "crates/iris-api/Cargo.toml").read_text())["package"]["version"]
        for workflow, marker, name in [("media-sdk-release", "id: meta", "media-sdk-v12"),
                                       ("plugin-sdk-publish", "id: crate-version", f"plugin-sdk-v{version}")]:
            script = self.workflow_script(workflow, marker)
            for event, ref, publish, ok in [
                ("push", "refs/tags/" + name, "", True),
                ("workflow_dispatch", "refs/heads/codex/iris-next", "false", True),
                ("workflow_dispatch", "refs/tags/" + name, "false", True),
                ("workflow_dispatch", "refs/heads/codex/iris-next", "true", False),
                ("workflow_dispatch", "refs/tags/" + name + "-wrong", "true", False),
            ]:
                with self.subTest(workflow=workflow, ref=ref, publish=publish), tempfile.TemporaryDirectory() as directory:
                    output = Path(directory) / "output"
                    env = dict(PATH=os.environ["PATH"], GITHUB_EVENT_NAME=event, GITHUB_OUTPUT=str(output),
                               GITHUB_REF=ref, GITHUB_REF_NAME=ref.split("/")[-1], INPUT_PUBLISH=publish,
                               GITHUB_REPOSITORY="Alpenl/iris", INPUT_TAG=name)
                    run = subprocess.run(["bash", "-c", script], cwd=package.ROOT, env=env, capture_output=True, text=True)
                    self.assertEqual(run.returncode == 0, ok, run.stderr)
                    if ok:
                        self.assertNotIn("publish=true", output.read_text())
                    else:
                        self.assertFalse(output.exists())

    def test_media_draft_or_listing_error_stops_before_create(self):
        script = self.workflow_script("media-sdk-release", "name: Verify approval and publish")
        # Exercise the release listing decision in isolation. Every external operation is a stub.
        stub = """
        sha256sum() { return 0; }
        python3() { return 0; }
        gh() {
          if [[ "$1" == api && "$2" == --paginate ]]; then
            [[ "$LISTING" != error ]] || return 1
            echo "$LISTING"
          else
            echo "$1 $2" >> "$RUNNER_TEMP/operations"
            return 1
          fi
        }
        """
        with tempfile.TemporaryDirectory() as directory:
            (Path(directory) / "candidate/media-sdk-release").mkdir(parents=True)
            operations = Path(directory) / "operations"
            for listing in ("media-sdk-v13", "error", "media-sdk-v12"):
                with self.subTest(listing=listing):
                    env = dict(PATH=os.environ["PATH"], RUNNER_TEMP=directory, SDK_TAG="media-sdk-v13",
                               GITHUB_REPOSITORY="Alpenl/iris", DIGEST="0" * 64, LISTING=listing)
                    run = subprocess.run(["bash", "-c", stub + script], env=env, capture_output=True)
                    self.assertNotEqual(run.returncode, 0)
                    if listing == "media-sdk-v12":
                        self.assertEqual(operations.read_text().strip(), "release create")
                    else:
                        self.assertFalse(operations.exists())

    def test_only_explicit_signed_dispatch_on_matching_tag_can_request_publication(self):
        root = package.ROOT
        script = self.workflow_script("release-build", "id: meta")
        version = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
        tag = f"refs/tags/v{version}"
        for event, ref, mode, publish, expected in [
            ("workflow_dispatch", "refs/heads/codex/iris-next", "local", "false", ("local", "false")),
            ("workflow_dispatch", "refs/heads/main", "local", "false", ("local", "false")),
            ("workflow_dispatch", tag, "local", "false", ("local", "false")),
            ("workflow_dispatch", tag, "local", "true", None),
            ("workflow_dispatch", "refs/heads/codex/iris-next", "release", "true", None),
            ("workflow_dispatch", "refs/heads/main", "release", "false", None),
            ("workflow_dispatch", tag + "1", "release", "true", None),
            ("workflow_dispatch", tag, "release", "false", ("release", "false")),
            ("workflow_dispatch", tag, "release", "true", ("release", "true")),
            ("push", tag, "", "", ("local", "false")),
        ]:
            with self.subTest(event=event, ref=ref, mode=mode, publish=publish), \
                    tempfile.TemporaryDirectory() as directory:
                output = Path(directory) / "output"
                env = dict(PATH=os.environ["PATH"], GITHUB_EVENT_NAME=event, GITHUB_OUTPUT=str(output),
                           GITHUB_REF=ref, GITHUB_REF_NAME=ref.split("/")[-1], INPUT_PUBLISH=publish,
                           GITHUB_REPOSITORY="Alpenl/iris", INPUT_MODE=mode, INPUT_VERSION=version)
                run = subprocess.run(["bash", "-c", script], cwd=root, env=env, capture_output=True, text=True)
                if expected is None:
                    self.assertNotEqual(run.returncode, 0)
                    self.assertFalse(output.exists())
                    continue
                self.assertEqual(run.returncode, 0, run.stderr)
                values = dict(line.split("=", 1) for line in output.read_text().splitlines())
                self.assertEqual((values["mode"], values["publish"]), expected)


if __name__ == "__main__":
    unittest.main()
