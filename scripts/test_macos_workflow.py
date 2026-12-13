"""Check the macOS release note against synthetic package metadata."""

import hashlib
import json
from pathlib import Path
import tempfile
import unittest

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
            for ext in ("dmg", "zip"):
                binary = f"{stem}.{ext}"
                payload = binary.encode()
                (folder / binary).write_bytes(payload)
                digest = hashlib.sha256(payload).hexdigest()
                sums.append(f"{digest}  {binary}\n")
                manifest = {"target": target, "version": self.version, "mode": "local",
                            "binary_sha256": digest, "signing": "ad-hoc-local-not-developer-id",
                            "notarization": "not-requested"}
                if pin:
                    manifest.update(signing="self-signed-keychain-continuity", signing_certificate_sha256=pin)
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
        for fields in ({"signing_certificate_sha256": "cd" * 32}, {"signing_certificate_sha256": None},
                       {"signing": "ad-hoc-local-not-developer-id"}, {"binary_sha256": "aa" * 32},
                       {"version": "0.0.6"}, {"notarization": "accepted-and-stapled"}):
            self.packages(self.pin, **fields)
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                macos_local_note(self.version, self.downloads, self.pin)
