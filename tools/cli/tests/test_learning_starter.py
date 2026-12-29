"""Independent learning project export. No compiler, package manager or network required."""
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest

if not __package__:
    sys.path.insert(0, str(Path(__file__).resolve().parents[3]))

from tools.cli import sdk_reference as sdk


class LearningStarter(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name)

    def export(self, target, status=0, *, cwd=None):
        env = {key: str(self.home) for key in ("HOME", "USERPROFILE", "TMP", "TEMP", "TMPDIR")}
        if os.name == "nt":
            env["SystemRoot"] = os.environ["SystemRoot"]
        run = subprocess.run([sys.executable, "-B", sdk.__file__, "--export-learning", target],
                             cwd=cwd or self.home, env=env, capture_output=True, stdin=subprocess.DEVNULL, timeout=30)
        self.assertEqual(run.returncode, status, run.stderr)
        self.assertFalse(run.stderr)
        self.assertNotIn(os.fsencode(self.home), run.stdout)
        result = json.loads(run.stdout)
        self.assertEqual(result["ok"], status == 0)
        if status == 0:
            self.assertEqual(result["scope"], "learning_projects")
            self.assertTrue(result["consumer_created"])
            self.assertFalse(result["runtime_tested"])

    def test_empty_destination_moves_with_exact_guest_locks_and_local_sdk(self):
        target = self.home / "original"
        target.mkdir()
        self.export(".", cwd=target)
        root = target.rename(self.home / "自己的工程 moved")
        self.assertEqual({p.name for p in root.iterdir()}, {
            "notebook", "highlights", "reference", "vendor", "README.md",
            "Cargo.toml", "Cargo.lock", "rust-toolchain.toml",
        })
        sdk.verify(sdk.ROOT, root / "reference")
        for path in root.rglob("*"):
            self.assertFalse(path.is_symlink())
            if path.is_file():
                data = path.read_bytes()
                for private in (sdk.ROOT, target, "../../../../crates/iris-plugin-sdk"):
                    self.assertNotIn(os.fsencode(private), data, path)
        cargo = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
        self.assertEqual(set(cargo["workspace"]["members"]), {"vendor/iris-api", "vendor/iris-plugin-sdk"})
        for path in ("iris-plugin-sdk/src/lib.rs", "iris-api/src/lib.rs",
                     "iris-plugin-sdk/examples/validate-manifest.rs"):
            self.assertEqual((root / "vendor" / path).read_bytes(), (sdk.ROOT / "crates" / path).read_bytes())
        for license in ("LICENSE-MIT", "LICENSE-APACHE"):
            self.assertEqual((root / "vendor" / license).read_bytes(), (sdk.ROOT / license).read_bytes())
        for guest in ("notebook", "highlights"):
            original = sdk.ROOT / sdk.LEARNING / guest
            output = root / guest
            expected = {"Cargo.toml", "Cargo.lock", "plugin.json", "src/lib.rs"}
            if guest == "highlights":
                expected.add("src/tests.rs")
            self.assertEqual({p.relative_to(output).as_posix() for p in output.rglob("*") if p.is_file()}, expected)
            for path in expected - {"Cargo.toml"}:
                self.assertEqual((output / path).read_bytes(), (original / path).read_bytes())
            manifest = (original / "Cargo.toml").read_bytes()
            self.assertEqual((output / "Cargo.toml").read_bytes(),
                             manifest.replace(b"../../../../crates/iris-plugin-sdk", b"../vendor/iris-plugin-sdk"))
            info = json.loads((output / "plugin.json").read_bytes())
            self.assertEqual(info["id"], f"studio.{guest}")
            self.assertEqual(info["api_version"], "0.0.9")
            self.assertEqual([c["id"] for c in info["commands"]], [p["id"] for p in info["dock_panels"]])

    def test_another_export_never_uses_previous_editor_changes_or_builds(self):
        first = self.home / "author"
        self.export(first)
        source = first / "notebook/src/lib.rs"
        source.write_bytes(b"local changes")
        (first / "highlights/plugin.wasm").write_bytes(b"previous build")
        self.export(first, 1)
        self.assertEqual(source.read_bytes(), b"local changes")
        other = self.home / "second"
        self.export(other)
        self.assertFalse((other / "highlights/plugin.wasm").exists())
        self.assertEqual((other / "notebook/src/lib.rs").read_bytes(),
                         (sdk.ROOT / sdk.LEARNING / "notebook/src/lib.rs").read_bytes())
        self.assertEqual((first / "notebook/Cargo.lock").read_bytes(), (other / "notebook/Cargo.lock").read_bytes())

    def test_hidden_files_and_links_do_not_make_a_destination_empty(self):
        saved = self.home / "existing"
        saved.mkdir()
        marker = saved / ".hidden"
        marker.write_bytes(b"keep")
        self.export(marker, 1)
        self.export(saved, 1)
        self.assertEqual(marker.read_bytes(), b"keep")
        self.assertEqual(list(saved.iterdir()), [marker])
        if os.name == "posix":
            empty = self.home / "empty"
            empty.mkdir()
            linked = self.home / "link"
            linked.symlink_to(empty, target_is_directory=True)
            self.export(linked, 1)
            self.assertEqual(list(empty.iterdir()), [])

    def test_guest_allowlist_and_stale_or_unsafe_inputs(self):
        root = self.home / "snapshot"
        tools = runpy.run_path(str(sdk.ROOT / "scripts/iris-plugin.py"))
        for name in (sdk.SDK / "tests/fixtures/rust/Cargo.lock", Path("tools/cli/templates/learning.md")):
            (root / name).parent.mkdir(parents=True)
            shutil.copyfile(sdk.ROOT / name, root / name)
        for guest in ("notebook", "highlights"):
            project = root / sdk.LEARNING / guest
            project.mkdir(parents=True)
            for name in ("plugin.json", "Cargo.toml", "Cargo.lock", "src/lib.rs", "src/tests.rs"):
                source = sdk.ROOT / sdk.LEARNING / guest / name
                if source.exists():
                    (project / name).parent.mkdir(exist_ok=True)
                    shutil.copyfile(source, project / name)
        project = root / sdk.LEARNING / "notebook"
        for name in (".cargo/config.toml", "plugin.wasm", "src/local.rs", "assets/draft.md", "build.rs"):
            (project / name).parent.mkdir(exist_ok=True)
            (project / name).write_bytes(b"personal material")
        files = sdk.learning_files(root, tools)
        self.assertNotIn(b"personal material", b"".join(files.values()))
        lock = project / "Cargo.lock"
        guest_lock = lock.read_bytes()
        lock.unlink()
        with self.assertRaises(sdk.Drift):
            sdk.learning_files(root, tools)
        lock.write_bytes(guest_lock)
        for name, old, new in (
            ("Cargo.lock", b'0.0.10', b'0.0.9'),
            ("Cargo.lock", b'checksum = "', b'checksum = "a'),
            ("Cargo.toml", b"../../../../crates", b"/private/other"),
            ("Cargo.toml", b"[lib]", b'[build-dependencies]\nlocal = { path = "/private/other" }\n[lib]'),
            ("plugin.json", b"studio.notebook", b"vendor.replaced"),
            ("plugin.json", b'"protocol": 2', b'"protocol": 2, "protocol": 2'),
        ):
            with self.subTest(file=name, pattern=old):
                path = project / name
                original = path.read_bytes()
                self.assertIn(old, original)
                path.write_bytes(original.replace(old, new, 1))
                with self.assertRaises(ValueError):
                    sdk.learning_files(root, tools)
                path.write_bytes(original)
        if os.name == "posix":
            source = project / "src/lib.rs"
            source.unlink()
            source.symlink_to(project / "src/local.rs")
            with self.assertRaises(sdk.Drift):
                sdk.learning_files(root, tools)


if __name__ == "__main__":
    unittest.main()
