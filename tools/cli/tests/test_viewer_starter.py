"""Offline tests of the maintainer's portable viewer export. No Cargo or plugin execution."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest

if not __package__:
    sys.path.insert(0, str(Path(__file__).resolve().parents[3]))

from tools.cli import sdk_reference as sdk
from tools.cli.tests.author_archive import check_build_paths, compare_build_output


class ViewerStarter(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def generate(self, destination, status=0, *args):
        env = {name: str(self.root) for name in ("HOME", "USERPROFILE", "TMP", "TEMP", "TMPDIR")}
        if os.name == "nt":
            env["SystemRoot"] = os.environ["SystemRoot"]
        result = subprocess.run(
            [sys.executable, "-B", sdk.__file__, "--export-viewer", destination, *args],
            cwd=self.root, env=env, capture_output=True, stdin=subprocess.DEVNULL, timeout=30, check=False,
        )
        self.assertEqual(result.returncode, status, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report["ok"], status == 0)
        return report

    def test_no_implicit_tool_and_no_relative_vendor_executable(self):
        target = self.root / "new"
        failure = self.generate(target, 1, "--vendor-cargo", "cargo")
        self.assertEqual(failure["diagnostics"][0]["field"], "cargo")
        self.assertFalse(target.exists())
        report = self.generate(target)
        self.assertFalse(report["registry_vendored"])
        self.assertFalse((target / ".cargo").exists())
        self.assertFalse((target / "rust-vendor").exists())

    def test_dependency_export_checks_complete_file_set_identity_and_checksum(self):
        from hashlib import sha256
        vendor = self.root / "rust-vendor"
        crate = vendor / "fixture-0.0.1"
        crate.mkdir(parents=True)
        manifest = b'[package]\nname="fixture"\nversion="0.0.1"\n'
        digest = sha256(b"trusted package").hexdigest()
        lock = ('version = 4\n[[package]]\n' + manifest.decode().split("\n", 1)[1] +
                'source = "registry+https://github.com/rust-lang/crates.io-index"\n' +
                f'checksum = "{digest}"\n').encode()
        cargo = crate / "Cargo.toml"
        cargo.write_bytes(manifest)
        checks = crate / ".cargo-checksum.json"
        record = {"package": digest, "files": {"Cargo.toml": sha256(manifest).hexdigest()}}
        checks.write_text(json.dumps(record))
        sdk.verify_vendor(vendor, lock)
        for path, data in (
            (checks, json.dumps(record | {"package": "f" * 64}).encode()),
            (checks, json.dumps(record | {"files": {}}).encode()),
            (crate / "unexpected", b"extra"),
            (cargo, manifest + b"# changed"),
        ):
            old = path.read_bytes() if path.exists() else None
            path.write_bytes(data)
            with self.subTest(path=path.name), self.assertRaises(sdk.Drift):
                sdk.verify_vendor(vendor, lock)
            if old is None:
                path.unlink()
            else:
                path.write_bytes(old)
        wrong = manifest.replace(b"fixture", b"foreign")
        cargo.write_bytes(wrong)
        checks.write_text(json.dumps(record | {"files": {"Cargo.toml": sha256(wrong).hexdigest()}}))
        with self.assertRaises(sdk.Drift):
            sdk.verify_vendor(vendor, lock)
        with self.assertRaises(sdk.Drift):
            sdk.verify_vendor(vendor, lock.replace(b"registry+", b"git+"))

    def test_move_outside_the_checkout_and_edit_only_author_files(self):
        original = self.root / "starter"
        report = self.generate(original)
        self.assertEqual(report["scope"], "viewer_project")
        self.assertFalse(report["runtime_tested"])
        project = original.rename(self.root / "my plugin")
        self.assertEqual({p.name for p in project.iterdir()}, {
            "Cargo.toml", "Cargo.lock", "README.md", "plugin.json", "reference", "src", "tests", "vendor",
        })
        self.assertFalse(any(path.is_symlink() for path in project.rglob("*")))
        for name in ("plugin.json", "src/lib.rs", "src/tests.rs"):
            self.assertEqual((project / name).read_bytes(), (sdk.ROOT / sdk.VIEWER / name).read_bytes())
        self.assertIn("../reference/replay.rs", (project / "tests/reference.rs").read_text(encoding="utf-8"))
        package = tomllib.loads((project / "Cargo.toml").read_text(encoding="utf-8"))
        self.assertFalse(package["package"]["publish"])
        self.assertIn("cdylib", package["lib"]["crate-type"])
        self.assertEqual(package["dependencies"], {"iris-plugin-sdk": {"path": "vendor/iris-plugin-sdk"}})
        lock = tomllib.loads((project / "Cargo.lock").read_text(encoding="utf-8"))["package"]
        pinned = tomllib.loads((sdk.ROOT / sdk.SDK / "tests/fixtures/rust/Cargo.lock")
                               .read_text(encoding="utf-8"))["package"]
        self.assertEqual([p for p in lock if "source" in p], [p for p in pinned if "source" in p])
        self.assertEqual({p["name"]: p["version"] for p in lock if "source" not in p}, {
            "iris-api": "0.0.10", "iris-plugin-sdk": "0.0.10", "iris-viewer-example": "0.0.1",
        })
        for path in ("iris-api/src/v2/viewer.rs", "iris-plugin-sdk/src/viewer.rs",
                     "iris-plugin-sdk/examples/validate-manifest.rs"):
            self.assertEqual((project / "vendor" / path).read_bytes(), (sdk.ROOT / "crates" / path).read_bytes())
        manifest = project / "plugin.json"
        wire = json.loads(manifest.read_bytes())
        wire.update(id="studio.cards", viewer={"experiment": 1, "magic_hex": b"cards\n".hex()})
        manifest.write_text(json.dumps(wire), encoding="utf-8")
        reference = sdk.verify(sdk.ROOT, project / "reference")
        self.assertNotEqual(json.loads(reference["0.0.10/plugin.json"]), wire)
        self.assertEqual(self.generate(project, 1)["diagnostics"][0]["reason"], "FileExistsError")
        self.assertEqual(json.loads(manifest.read_bytes()), wire)

    def test_export_does_not_overwrite_a_file_or_an_empty_directory(self):
        target = self.root / "existing"
        target.write_bytes(b"keep")
        self.generate(target, 1)
        self.assertEqual(target.read_bytes(), b"keep")
        empty = self.root / "empty"
        empty.mkdir()
        self.generate(empty, 1)
        self.assertEqual(list(empty.iterdir()), [])

    def test_reference_drift_is_detected_after_copying(self):
        target = self.root / "starter"
        self.generate(target)
        copy = self.root / "author"
        shutil.copytree(target / "reference", copy)
        (copy / "0.0.10/plugin.json").write_text("{}", encoding="utf-8")
        with self.assertRaises(sdk.Drift):
            sdk.verify(sdk.ROOT, copy)
        sdk.verify(sdk.ROOT, target / "reference")

    def test_local_dependency_paths_are_reported_without_echoing_them(self):
        for path in (b"/Users/private-name/.cargo/registry/src/dep/lib.rs",
                     b"/home/private-name/.cargo/registry/src/dep/lib.rs",
                     br"C:\Users\private-name\.cargo\registry\src\dep\lib.rs",
                     os.fsencode(self.root / "private-name" / "src" / "lib.rs")):
            with self.assertRaisesRegex(ValueError, "remap-path-prefix") as error:
                check_build_paths(path, self.root)
            self.assertNotIn("private-name", str(error.exception))
        check_build_paths(b"/cargo/registry/src/example/lib.rs /viewer/src/lib.rs", self.root)

    def test_private_target_detects_a_stale_copy_without_claiming_unavailable_evidence(self):
        original = b"starter bytes"
        self.assertFalse(compare_build_output(self.root, original))
        built = self.root / "build/wasm32-unknown-unknown/release/iris_viewer_example.wasm"
        built.parent.mkdir(parents=True)
        with self.assertRaisesRegex(ValueError, "missing viewer module"):
            compare_build_output(self.root, original)
        built.write_bytes(original)
        self.assertTrue(compare_build_output(self.root, original))
        for changed in (b"changed bytes", original[:-1], original + b"!"):
            with self.assertRaisesRegex(ValueError, "differs"):
                compare_build_output(self.root, changed)
        self.assertEqual(built.read_bytes(), original)


if __name__ == "__main__":
    unittest.main()
