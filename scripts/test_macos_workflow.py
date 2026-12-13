"""Check the macOS release note against synthetic package metadata."""

from contextlib import nullcontext
import hashlib
from itertools import takewhile
import json
import os
from pathlib import Path
import subprocess
import tempfile
import textwrap
import tomllib
from types import SimpleNamespace
import unittest
from unittest.mock import patch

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
    def test_manual_run_on_tag_honors_inputs_and_only_tag_push_auto_publishes(self):
        root = package.ROOT
        workflow = (root / ".github/workflows/release-build.yml").read_text(encoding="utf-8")
        lines = workflow.split("id: meta", 1)[1].split("run: |", 1)[1].splitlines(keepends=True)
        script = textwrap.dedent("".join(takewhile(lambda line: not line.strip() or line.startswith(" " * 10), lines)))
        version = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
        tag = f"refs/tags/v{version}"
        for credentials in ("false", "true"):
            for event, ref, publish, expected in [
                ("workflow_dispatch", "refs/heads/main", "false", ("local", "false")),
                ("workflow_dispatch", tag, "false", ("local", "false")),
                ("workflow_dispatch", tag, "true", ("local", "true")),
                ("push", tag, "", ("release" if credentials == "true" else "local", "true")),
            ]:
                with self.subTest(event=event, ref=ref, publish=publish, credentials=credentials), \
                        tempfile.TemporaryDirectory() as directory:
                    output = Path(directory) / "output"
                    env = dict(PATH=os.environ["PATH"], GITHUB_EVENT_NAME=event, GITHUB_OUTPUT=str(output),
                               GITHUB_REF=ref, GITHUB_REF_NAME=ref.split("/")[-1], INPUT_PUBLISH=publish,
                               INPUT_MODE="local", INPUT_VERSION=version)
                    env.update({key: credentials for key in (
                        "HAS_WIN_PFX", "HAS_MAC_P12", "HAS_APPLE_ID", "HAS_APPLE_PW", "HAS_TEAM_ID")})
                    subprocess.run(["bash", "-c", script], cwd=root, env=env, check=True)
                    values = dict(line.split("=", 1) for line in output.read_text().splitlines())
                    self.assertEqual((values["mode"], values["publish"]), expected)
