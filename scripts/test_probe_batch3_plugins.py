"""Offline unit tests for scripts/probe_batch3_plugins.py (Ed25519, packaging, tamper & fail-closed checks)."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch
import zipfile

if __package__:
    from . import probe_batch3_plugins as probe
else:
    import probe_batch3_plugins as probe


class Batch3PluginProbeTests(unittest.TestCase):
    def test_ed25519_matches_rfc8032_test_vector_1_and_verifies_strictly(self):
        seed = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
        pk = probe.ed25519_pubkey(seed)
        sig = probe.ed25519_sign(seed, b"")
        self.assertEqual(
            pk.hex(),
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        )
        self.assertEqual(
            sig.hex(),
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
            "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        )
        self.assertTrue(probe.ed25519_verify(pk, b"", sig))
        # Flip 1 bit in signature, message, or public key -> must fail
        bad_sig = bytearray(sig)
        bad_sig[0] ^= 0x01
        self.assertFalse(probe.ed25519_verify(pk, b"", bytes(bad_sig)))
        self.assertFalse(probe.ed25519_verify(pk, b"x", sig))
        bad_pk = bytearray(pk)
        bad_pk[0] ^= 0x01
        self.assertFalse(probe.ed25519_verify(bytes(bad_pk), b"", sig))
        # Reject non-canonical s >= _L, all-zero signature, and identity/small-order public key
        non_canon_s = sig[:32] + (int.from_bytes(sig[32:], "little") + probe._L).to_bytes(32, "little")
        self.assertFalse(probe.ed25519_verify(pk, b"", non_canon_s))
        self.assertFalse(probe.ed25519_verify(pk, b"", b"\x00" * 64))
        self.assertFalse(probe.ed25519_verify(b"\x01" + b"\x00" * 31, b"", sig))

    def test_prepare_packages_requires_deno_unless_stub_opted_in_and_detects_all_tampering(self):
        with tempfile.TemporaryDirectory(prefix="iris-b3-unit-") as tmp:
            out = Path(tmp).resolve() / "pkgs"
            fake_wasm = Path(tmp).resolve() / "fake.wasm"
            fake_wasm.write_bytes(b"\x00asm\x01\x00\x00\x00")

            # Without --deno, prepare_packages MUST fail closed by default (IR-154)
            with self.assertRaisesRegex(ValueError, "--deno is required"):
                probe.prepare_packages(out, deno_bin=None, pdf_wasm_path=fake_wasm)

            info = probe.prepare_packages(
                out, deno_bin=None, pdf_wasm_path=fake_wasm, allow_stub_tsx=True
            )
            self.assertFalse(info["deno_transpiled"])

            scripts_spec = json.loads((out / "scripts_probe.json").read_text(encoding="utf-8"))
            pdf_spec = json.loads((out / "pdf_probe.json").read_text(encoding="utf-8"))
            self.assertTrue({"counter", "tsx_panel", "hostile"} <= set(scripts_spec))
            self.assertFalse(scripts_spec["deno_transpiled"])
            self.assertTrue(scripts_spec["tsx_stub_used"])
            self.assertEqual(len(scripts_spec["tsx_source_sha256"]), 64)
            self.assertEqual(set(pdf_spec), {"v1", "v2"})
            self.assertEqual(info["scripts"]["counter"]["plugin_id"], "demo.counter")

            # probe_scripts MUST reject stub-built scripts_probe.json unless explicitly opted in
            fake_test = Path(tmp).resolve() / "iris-test"
            fake_test.write_bytes(b"stub")
            with self.assertRaisesRegex(ValueError, "deno_transpiled"):
                probe.probe_scripts(fake_test, out)

            for key in ("counter", "tsx_panel", "hostile"):
                archive = probe.verify_signed_spec(out, scripts_spec[key])
                with zipfile.ZipFile(archive) as zf:
                    names = sorted(zf.namelist())
                    self.assertIn("plugin.json", names)
                    self.assertEqual(len(names), 2)
                    for member in zf.infolist():
                        self.assertEqual(member.compress_type, zipfile.ZIP_STORED)
            for spec in pdf_spec.values():
                probe.verify_signed_spec(out, spec)

            # IR-116 tamper matrix: SHA256SUMS, all-zero sig, 1-bit flipped sig, wrong pubkey, archive byte
            counter_spec = scripts_spec["counter"]
            rel_dir = out / counter_spec["release_dir"]
            sums_path = rel_dir / "SHA256SUMS"
            sig_path = rel_dir / "SHA256SUMS.sig"
            orig_sums = sums_path.read_bytes()
            orig_sig = sig_path.read_bytes()

            # 1. Empty or corrupted SHA256SUMS must fail
            sums_path.write_bytes(b"")
            with self.assertRaisesRegex(ValueError, "SHA256SUMS content mismatch"):
                probe.verify_signed_spec(out, counter_spec)
            sums_path.write_bytes(b"0" * 64 + b"  " + counter_spec["archive"].encode("ascii") + b"\n")
            with self.assertRaisesRegex(ValueError, "SHA256SUMS content mismatch"):
                probe.verify_signed_spec(out, counter_spec)
            sums_path.write_bytes(orig_sums)

            # 2. All-zero 64-byte signature must fail Ed25519 verification
            sig_path.write_bytes(b"\x00" * 64)
            with self.assertRaisesRegex(ValueError, "invalid Ed25519 signature"):
                probe.verify_signed_spec(out, counter_spec)

            # 3. 1-bit flipped signature must fail Ed25519 verification
            flipped = bytearray(orig_sig)
            flipped[-1] ^= 0x01
            sig_path.write_bytes(bytes(flipped))
            with self.assertRaisesRegex(ValueError, "invalid Ed25519 signature"):
                probe.verify_signed_spec(out, counter_spec)
            sig_path.write_bytes(orig_sig)

            # 4. Wrong public key must fail Ed25519 verification
            wrong_pk_spec = dict(
                counter_spec,
                public_key_hex=probe.ed25519_pubkey(b"\x11" * 32).hex(),
            )
            with self.assertRaisesRegex(ValueError, "invalid Ed25519 signature"):
                probe.verify_signed_spec(out, wrong_pk_spec)

            # 5. Tampering one byte of a signed archive must fail digest verification
            target = rel_dir / counter_spec["archive"]
            data = bytearray(target.read_bytes())
            data[-1] ^= 0xFF
            target.write_bytes(bytes(data))
            with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
                probe.verify_signed_spec(out, counter_spec)

    def test_prepare_packages_with_real_deno_transpiles_panel_tsx(self):
        deno = shutil.which("deno")
        if not deno:
            self.skipTest("deno not installed")
        with tempfile.TemporaryDirectory(prefix="iris-b3-deno-") as tmp:
            out = Path(tmp).resolve() / "pkgs"
            fake_wasm = Path(tmp).resolve() / "fake.wasm"
            fake_wasm.write_bytes(b"\x00asm\x01\x00\x00\x00")
            info = probe.prepare_packages(out, deno_bin=Path(deno), pdf_wasm_path=fake_wasm)
            self.assertTrue(info["deno_transpiled"])
            scripts_spec = json.loads((out / "scripts_probe.json").read_text(encoding="utf-8"))
            self.assertTrue(scripts_spec["deno_transpiled"])
            self.assertFalse(scripts_spec["tsx_stub_used"])
            tsx_archive = probe.verify_signed_spec(out, scripts_spec["tsx_panel"])
            with zipfile.ZipFile(tsx_archive) as zf:
                compiled_js = zf.read("plugin.js").decode("utf-8")
            self.assertIn("export function panel", compiled_js)
            self.assertNotIn("<ui.Button", compiled_js)

    def test_build_pdf_viewer_wasm_selects_manifest_package_artifact_not_stale_legacy_wasm(self):
        with tempfile.TemporaryDirectory(prefix="iris-b3-wasm-") as tmp:
            target = Path(tmp).resolve() / "target"
            rel = target / "wasm32-unknown-unknown/release"
            rel.mkdir(parents=True)
            (rel / "iris_document_viewer.wasm").write_bytes(b"stale-legacy")
            (rel / "studio_document_viewer.wasm").write_bytes(b"\x00asm\x01\x00\x00\x00fresh")
            with patch.object(probe.subprocess, "run", return_value=subprocess.CompletedProcess([], 0)):
                wasm = probe.build_pdf_viewer_wasm(probe.REPO_ROOT, target)
            self.assertEqual(wasm, b"\x00asm\x01\x00\x00\x00fresh")

    def test_ordinary_binary_baseline_accepts_ordinary_and_rejects_devtools(self):
        with tempfile.TemporaryDirectory(prefix="iris-b3-ord-") as tmp:
            root = Path(tmp).resolve()
            fake_bin = root / "iris"
            fake_bin.write_bytes(b"stub")

            def ordinary_run(cmd, **kwargs):
                if "--check-startup" in cmd:
                    return subprocess.CompletedProcess(cmd, 0, stdout="startup ok, idle, closed\n", stderr="")
                return subprocess.CompletedProcess(
                    cmd, 1, stdout="", stderr="usage: iris [--check-startup] [--profile-dir PATH]\n"
                )

            with patch.object(probe.subprocess, "run", side_effect=ordinary_run):
                probe.verify_ordinary_binary_baseline(fake_bin, root, {})

            def devtools_run(cmd, **kwargs):
                if "--check-startup" in cmd:
                    return subprocess.CompletedProcess(cmd, 0, stdout="startup ok, idle, closed\n", stderr="")
                return subprocess.CompletedProcess(
                    cmd, 1, stdout="", stderr="temporary profile selection rejected: path outside fixture\n"
                )

            with patch.object(probe.subprocess, "run", side_effect=devtools_run):
                with self.assertRaisesRegex(RuntimeError, "not devtools"):
                    probe.verify_ordinary_binary_baseline(fake_bin, root, {})

    def test_probe_v01_fails_closed_without_windows_uia_and_baseline_only_reports_passed_false(self):
        with tempfile.TemporaryDirectory(prefix="iris-b3-v01-") as tmp:
            root = Path(tmp).resolve()
            fake_bin = root / "iris"
            fake_bin.write_bytes(b"stub")

            def fake_run(cmd, **kwargs):
                if "--check-startup" in cmd:
                    return subprocess.CompletedProcess(cmd, 0, stdout="startup ok, idle, closed\n", stderr="")
                if "--dev-profile" in cmd:
                    return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="usage: iris [--check-startup]\n")
                if "--init-profile" in cmd:
                    return subprocess.CompletedProcess(cmd, 0, stdout="profile initialized\n", stderr="")
                if "--verify-profile" in cmd:
                    return subprocess.CompletedProcess(cmd, 0, stdout="profile verified\n", stderr="")
                raise AssertionError(f"unexpected cmd: {cmd}")

            with patch.object(probe.subprocess, "run", side_effect=fake_run):
                with self.assertRaisesRegex(RuntimeError, "requires --windows-uia"):
                    probe.probe_v01(fake_bin, windows_uia=False)
                res = probe.probe_v01(fake_bin, windows_uia=False, baseline_only=True)
            self.assertFalse(res["passed"])
            self.assertTrue(res["baseline_only"])
            self.assertFalse(res["v01_samples_verified"])

    def test_v01_windows_uia_script_and_runner_hardening(self):
        self.assertIn("Assert-NoPdfWorker", probe.WINDOWS_V01_UIA)
        self.assertIn("webdav-zero-provider", probe.WINDOWS_V01_UIA)
        self.assertNotIn("-like \"*$expected*\"", probe.WINDOWS_V01_UIA)
        with tempfile.TemporaryDirectory(prefix="iris-b3-v01-uia-") as tmp:
            root = Path(tmp).resolve()
            profile = root / "profile"
            profile.mkdir()
            fake_bin = root / "iris.exe"
            fake_bin.write_bytes(b"stub")
            popen_kwargs: dict = {}
            ps_cmd: list[str] = []

            class FakeProc:
                pid = 9999

                def terminate(self):
                    pass

                def wait(self, timeout=None):
                    return 0

                def kill(self):
                    pass

            def fake_popen(cmd, **kwargs):
                popen_kwargs.update(kwargs)
                return FakeProc()

            def fake_run(cmd, **kwargs):
                ps_cmd.extend(cmd)
                return subprocess.CompletedProcess(cmd, 0, stdout="v01-uia-ok: ok\n", stderr="")

            with (
                patch.object(probe, "find_windows_powershell", return_value="powershell.exe"),
                patch.object(probe.subprocess, "Popen", side_effect=fake_popen),
                patch.object(probe.subprocess, "run", side_effect=fake_run),
            ):
                probe.run_v01_windows_uia(
                    fake_bin, profile, None, "", {}, mode="webdav-zero-provider", webdav_url="http://127.0.0.1:1/dav/"
                )
            self.assertNotEqual(popen_kwargs.get("stdout"), subprocess.PIPE)
            self.assertNotEqual(popen_kwargs.get("stderr"), subprocess.PIPE)
            self.assertIn("-Mta", ps_cmd)

    def test_run_exact_rust_test_rejects_zero_hits_and_protected_leak(self):
        with tempfile.TemporaryDirectory(prefix="iris-b3-rt-") as tmp:
            root = Path(tmp).resolve()
            fake_bin = root / "test-bin"
            fake_bin.write_bytes(b"stub")
            zero = subprocess.CompletedProcess(
                [], 0, stdout="running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 5 filtered out; finished in 0.00s\n", stderr=""
            )
            with patch.object(probe.subprocess, "run", return_value=zero):
                with self.assertRaisesRegex(RuntimeError, "exact test"):
                    probe.run_exact_rust_test(fake_bin, "demo::case", {}, root)
            leak = subprocess.CompletedProcess(
                [], 0,
                stdout="running 1 test\ntest demo::case ... ok\nSECRET-TOKEN\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n",
                stderr="",
            )
            with patch.object(probe.subprocess, "run", return_value=leak):
                with self.assertRaisesRegex(RuntimeError, "protected probe data"):
                    probe.run_exact_rust_test(fake_bin, "demo::case", {}, root, protected_output=("SECRET-TOKEN",))

    def test_minimal_pdf_has_valid_header_and_eof(self):
        pdf = probe.minimal_pdf_bytes()
        self.assertTrue(pdf.startswith(b"%PDF-1.4\n"))
        self.assertTrue(pdf.endswith(b"%%EOF\n"))
        self.assertEqual(len(hashlib.sha256(pdf).hexdigest()), 64)


if __name__ == "__main__":
    unittest.main()
