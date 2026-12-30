"""Independent candidate guest project export, offline lockfile and reproducibility tests."""
from hashlib import sha256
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
from tools.cli.tests.author_archive import canonical, check_build_paths, stored
from tools.cli.tests.legacy_packages import wasm_exports


def _wasm32_std_available() -> bool:
    if not shutil.which("rustc") or not shutil.which("cargo"):
        return False
    try:
        out = subprocess.run(
            ["rustc", "--print", "sysroot"], capture_output=True, text=True, check=True, timeout=15
        ).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        return False
    return any((Path(out) / "lib/rustlib/wasm32-unknown-unknown/lib").glob("libstd-*.rlib"))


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
            "notebook", "highlights", "culling", "document-viewer",
            "reference", "vendor", "README.md",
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
        for guest, expected_api, sources in sdk.LEARNING_PROJECTS:
            original = sdk.ROOT / sdk.LEARNING / guest
            output = root / guest
            expected = {"Cargo.toml", "Cargo.lock", "plugin.json", *sources}
            self.assertEqual({p.relative_to(output).as_posix() for p in output.rglob("*") if p.is_file()}, expected)
            for path in expected - {"Cargo.toml"}:
                self.assertEqual((output / path).read_bytes(), (original / path).read_bytes())
            manifest = (original / "Cargo.toml").read_bytes()
            self.assertEqual((output / "Cargo.toml").read_bytes(),
                             manifest.replace(b"../../../../crates/iris-plugin-sdk", b"../vendor/iris-plugin-sdk"))
            info = json.loads((output / "plugin.json").read_bytes())
            self.assertEqual(info["id"], f"studio.{guest}")
            self.assertEqual(info["api_version"], expected_api)
            if guest in ("notebook", "highlights"):
                self.assertEqual([c["id"] for c in info["commands"]], [p["id"] for p in info["dock_panels"]])
            elif guest == "culling":
                self.assertEqual([c["id"] for c in info["commands"]], ["photo_compare"])
                self.assertEqual(info["permissions"], ["ui_modal", "annotations"])
            elif guest == "document-viewer":
                self.assertEqual(info["permissions"], ["read_selected_resource"])
                self.assertEqual(info["viewer"]["experiment"], 1)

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
        for guest, _, sources in sdk.LEARNING_PROJECTS:
            project = root / sdk.LEARNING / guest
            project.mkdir(parents=True)
            for name in ("plugin.json", "Cargo.toml", "Cargo.lock", *sources):
                source = sdk.ROOT / sdk.LEARNING / guest / name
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

    def test_empty_cargo_cache_fails_offline_without_network(self):
        if not shutil.which("cargo"):
            self.skipTest("cargo not available")
        exported = self.home / "offline-fail"
        self.export(exported)
        empty_cargo = self.home / "empty-cargo-home"
        empty_cargo.mkdir()
        target = self.home / "empty-target"
        env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "SYSTEMROOT", "RUSTUP_HOME", "HOME", "USERPROFILE") if k in os.environ}
        env.update(
            CARGO_HOME=str(empty_cargo),
            CARGO_NET_OFFLINE="true",
            CARGO_TARGET_DIR=str(target),
            RUSTUP_AUTO_INSTALL="0",
        )
        run = subprocess.run(
            ["cargo", "check", "--offline", "--locked", "--manifest-path", str(exported / "culling/Cargo.toml")],
            cwd=exported, env=env, capture_output=True, text=True, stdin=subprocess.DEVNULL, timeout=60,
        )
        self.assertNotEqual(run.returncode, 0, "empty Cargo cache must fail offline without network")

    def test_cross_source_directory_reproducible_wasm_and_archive_bytes(self):
        if not _wasm32_std_available():
            self.skipTest("wasm32-unknown-unknown target std not installed")
        dir_a = self.home / "src-alpha" / "bundle"
        dir_b = self.home / "src-beta" / "deep" / "nested" / "bundle"
        dir_a.parent.mkdir(parents=True)
        dir_b.parent.mkdir(parents=True)
        self.export(dir_a)
        self.export(dir_b)
        for guest in ("culling", "document-viewer"):
            with self.subTest(guest=guest):
                wasm_a = sdk.build_reproducible_wasm(
                    dir_a / guest, self.home / f"target-a-{guest}", workspace_root=dir_a
                )
                wasm_b = sdk.build_reproducible_wasm(
                    dir_b / guest, self.home / f"target-b-{guest}", workspace_root=dir_b
                )
                bytes_a = wasm_a.read_bytes()
                bytes_b = wasm_b.read_bytes()
                check_build_paths(bytes_a, dir_a)
                check_build_paths(bytes_b, dir_b)
                wasm_exports(bytes_a)
                wasm_exports(bytes_b)
                self.assertEqual(
                    sha256(bytes_a).hexdigest(),
                    sha256(bytes_b).hexdigest(),
                    f"cross-source-directory .wasm SHA-256 diverged for {guest}",
                )
                # Pack both from their distinct directories and verify identical .irisplugin bytes.
                manifest_a = json.loads((dir_a / guest / "plugin.json").read_bytes())
                manifest_b = json.loads((dir_b / guest / "plugin.json").read_bytes())
                pkg_a = stored({"plugin.json": canonical(manifest_a), "plugin.wasm": bytes_a})
                pkg_b = stored({"plugin.json": canonical(manifest_b), "plugin.wasm": bytes_b})
                self.assertEqual(
                    sha256(pkg_a).hexdigest(),
                    sha256(pkg_b).hexdigest(),
                    f"cross-source-directory .irisplugin SHA-256 diverged for {guest}",
                )


if __name__ == "__main__":
    unittest.main()
