"""Offline unit tests for scripts/probe_batch3_plugins.py (Ed25519, packaging, tamper checks)."""
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
import zipfile

if __package__:
    from . import probe_batch3_plugins as probe
else:
    import probe_batch3_plugins as probe


class Batch3PluginProbeTests(unittest.TestCase):
    def test_ed25519_matches_rfc8032_test_vector_1(self):
        seed = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
        self.assertEqual(
            probe.ed25519_pubkey(seed).hex(),
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        )
        self.assertEqual(
            probe.ed25519_sign(seed, b"").hex(),
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
            "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        )

    def test_prepare_packages_generates_deterministic_signed_archives_and_detects_tampering(self):
        with tempfile.TemporaryDirectory(prefix="iris-b3-unit-") as tmp:
            out = Path(tmp).resolve() / "pkgs"
            fake_wasm = Path(tmp).resolve() / "fake.wasm"
            fake_wasm.write_bytes(b"\x00asm\x01\x00\x00\x00")
            info = probe.prepare_packages(out, deno_bin=None, pdf_wasm_path=fake_wasm)

            scripts_spec = json.loads((out / "scripts_probe.json").read_text(encoding="utf-8"))
            pdf_spec = json.loads((out / "pdf_probe.json").read_text(encoding="utf-8"))
            self.assertEqual(set(scripts_spec), {"counter", "tsx_panel", "hostile"})
            self.assertEqual(set(pdf_spec), {"v1", "v2"})
            self.assertEqual(info["scripts"]["counter"]["plugin_id"], "demo.counter")

            for spec in (*scripts_spec.values(), *pdf_spec.values()):
                archive = probe.verify_signed_spec(out, spec)
                with zipfile.ZipFile(archive) as zf:
                    names = sorted(zf.namelist())
                    self.assertIn("plugin.json", names)
                    self.assertEqual(len(names), 2)
                    for member in zf.infolist():
                        self.assertEqual(member.compress_type, zipfile.ZIP_STORED)

            # Tampering one byte of a signed archive must fail digest verification
            target = out / scripts_spec["counter"]["release_dir"] / scripts_spec["counter"]["archive"]
            data = bytearray(target.read_bytes())
            data[-1] ^= 0xFF
            target.write_bytes(bytes(data))
            with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
                probe.verify_signed_spec(out, scripts_spec["counter"])

    def test_minimal_pdf_has_valid_header_and_eof(self):
        pdf = probe.minimal_pdf_bytes()
        self.assertTrue(pdf.startswith(b"%PDF-1.4\n"))
        self.assertTrue(pdf.endswith(b"%%EOF\n"))
        self.assertEqual(len(hashlib.sha256(pdf).hexdigest()), 64)


if __name__ == "__main__":
    unittest.main()
