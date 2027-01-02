"""Offline checks for the 0.0.9 distribution. No guest, network or Cargo execution."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest.mock import patch

if __package__:
    from . import official_source as source
else:
    import official_source as source


def options(**changes):
    return argparse.Namespace(**(dict(output=source.ROOT / "Resources/Plugins", check=True,
                                     verify_embedded=False, no_build=False, backend="auto",
                                     container=False, native_host=False, verified_dir=None) | changes))


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


class OfficialSource(unittest.TestCase):
    def directory(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        return Path(temp.name).resolve()

    def copy(self):
        root = self.directory()
        for relative in source.required_paths():
            target = root / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source.ROOT / relative, target)
        return root

    def reject(self, root):
        error = AssertionError("unverified input reached the builder")
        with patch.object(source.subprocess, "run", side_effect=error) as runner:
            with self.assertRaises((ValueError, OSError)):
                source.run(options(output=root / "Resources/Plugins"), root=root)
            runner.assert_not_called()

    def test_isolated_old_checker_validates_archives_and_never_writes_into_checkout(self):
        packages = source.ROOT / "Resources/Plugins"
        before = {p.name: digest(p) for p in packages.iterdir()}
        old = source.ROOT / source.SNAPSHOT
        self.assertEqual(digest(old / "scripts/build-official-plugins.py"),
                         "b644ff62307e6096f55d24d6f3350801038751d456a0e8285148a79cd23c1c52")
        self.assertEqual(digest(old / "Cargo.lock"), "ee0ac786029a4c9922ef31e3c3201b86aa966bb780083bd1cd8e2bbbf5378691")
        with source.workspace() as frozen:
            self.assertNotEqual(frozen, source.ROOT)
            self.assertFalse((frozen / ".git").exists())
            self.assertEqual(digest(frozen / "apps/desktop/build.rs"),
                             "c29d214b6a0d6a1003cc4423214c7ad7801378bf6ef2cff4f31d7881d661d1d0")
            self.assertEqual((frozen / "apps/desktop/build.rs").read_bytes(),
                             (old / "apps/desktop/build.rs").read_bytes())
            self.assertEqual((frozen / "Cargo.lock").read_bytes(), (old / "Cargo.lock").read_bytes())
            for name in ("iris-api", "iris-plugin-sdk"):
                path = Path("crates") / name
                self.assertEqual(tomllib.loads((frozen / path / "Cargo.toml").read_text())["package"]["version"],
                                 "0.0.9")
                self.assertFalse(list((frozen / path).rglob("viewer.rs")))
            self.assertEqual((frozen / "scripts/build-official-plugins.py").read_bytes(),
                             (old / "scripts/build-official-plugins.py").read_bytes())
        self.assertFalse(frozen.exists())
        result = source.run(options())
        self.assertEqual(result["source_sha256"], "a6967e746148e8252d5fa2ae91b58e033a8c28469f850b0adce10ad6324f17b0")
        self.assertEqual(before, {p.name: digest(p) for p in packages.iterdir()})

    def test_mutated_inputs_and_updated_manifest_cannot_authorize_another_builder(self):
        root = self.copy()
        snap = root / source.SNAPSHOT
        inventory = snap / "inputs.json"
        original = inventory.read_bytes()
        builder = snap / "scripts/build-official-plugins.py"
        body = builder.read_bytes()
        builder.write_bytes(b"raise SystemExit(0)\n")
        self.reject(root)
        index = json.loads(original)
        index["files"]["scripts/build-official-plugins.py"] = digest(builder)
        inventory.write_text(json.dumps(index))
        self.reject(root)
        builder.write_bytes(body)
        inventory.write_bytes(original + b" ")
        self.reject(root)
        inventory.write_bytes(original)
        for path in (snap / "Cargo.lock", snap / "Cargo.toml", snap / "tools/cli/Cargo.toml",
                     snap / "crates/iris-api/src/lib.rs", root / "rust-toolchain.toml",
                     root / "crates/iris-plugin-sdk/src/json.rs", root / "crates/iris-plugin-guides/plugin.json",
                     root / "crates/iris-plugin-webdav/plugin.json",
                     *(snap / f"crates/iris-plugin-{name}" / file
                       for name in ("guides", "webdav") for file in ("plugin.json", "src/tests.rs")),
                     snap / "crates/iris-plugin-webdav/src/lib.rs", root / "crates/iris-plugin-webdav/src/browse.rs",
                     snap / "apps/desktop/build.rs",
                     snap / "apps/desktop/app.ico", snap / "apps/desktop/app.manifest",
                     root / "Resources/Plugins/iris.guides.irisplugin", root / "Resources/Plugins/index.json"):
            with self.subTest(name=path.relative_to(root)):
                data = path.read_bytes()
                path.write_bytes(data + b" ")
                self.reject(root)
                path.unlink()
                self.reject(root)
                path.write_bytes(data)

    def test_active_guest_tests_may_evolve_but_must_be_regular_files(self):
        root = self.copy()
        for name in ("guides", "webdav"):
            relative = Path(f"crates/iris-plugin-{name}/src/tests.rs")
            path = root / relative
            path.write_bytes(path.read_bytes() + b"\n// current SDK test\n")
            with source.workspace(root) as frozen:
                self.assertEqual((frozen / relative).read_bytes(), (root / source.SNAPSHOT / relative).read_bytes())
                self.assertNotEqual(path.read_bytes(), (frozen / relative).read_bytes())

            original = root / f"{name}.rs"
            path.rename(original)
            with self.subTest(guest=name, kind="missing"):
                self.reject(root)
            path.mkdir()
            with self.subTest(guest=name, kind="directory"):
                self.reject(root)
            path.rmdir()
            path.hardlink_to(original)
            with self.subTest(guest=name, kind="hardlink"):
                self.reject(root)
            path.unlink()
            if sys.platform != "win32":
                path.symlink_to(original)
                with self.subTest(guest=name, kind="symlink"):
                    self.reject(root)
                path.unlink()
            original.rename(path)

    def test_extra_files_links_empty_directories_and_unlisted_guests_stop_before_launch(self):
        root = self.copy()
        for item in (root / source.SNAPSHOT / "additional", root / source.SNAPSHOT / "scripts/sitecustomize.py",
                     root / "crates/iris-plugin-guides/build.rs", root / "crates/iris-plugin-webdav/src/extra.rs",
                     root / "Resources/Plugins/unknown.irisplugin"):
            item.write_bytes(b"extra")
            self.reject(root)
            item.unlink()
            item.mkdir()
            self.reject(root)
            item.rmdir()
        guest = root / "crates/iris-plugin-extra/plugin.json"
        guest.parent.mkdir()
        guest.write_bytes(b"{}")
        self.reject(root)
        guest.unlink()
        path = root / source.SNAPSHOT / "Cargo.lock"
        real = root / "other"
        path.rename(real)
        path.hardlink_to(real)
        self.reject(root)
        if sys.platform != "win32":
            path.unlink()
            path.symlink_to(real)
            self.reject(root)
            path.unlink()
            real.rename(path)
            directory = root / source.SNAPSHOT / "scripts"
            directory.rename(real)
            directory.symlink_to(real, target_is_directory=True)
            self.reject(root)

    def test_disabled_options_never_package_stale_targets_or_use_an_original_as_fresh(self):
        original = source.ROOT / "Resources/Plugins"
        out = self.directory() / "out"
        for changes in (dict(output=original), dict(output=original / "subdir"),
                        dict(output=source.ROOT / source.SNAPSHOT), dict(output=out, verified_dir=original),
                        dict(output=out, no_build=True), dict(output=out, verified_dir=out),
                        dict(output=out, backend="container", no_build=True)):
            with self.subTest(options=changes), patch.object(source.subprocess, "run") as child:
                with self.assertRaises((OSError, ValueError)):
                    source.run(options(check=False, verify_embedded=True, **changes))
                child.assert_not_called()
        self.assertFalse(out.exists())

    def test_host_change_is_independent_but_guest_build_settings_are_reviewed(self):
        root = self.copy()
        manifest = root / "Cargo.toml"
        original = manifest.read_text()
        host_only = original.replace('version = "0.0.67"', 'version = "0.0.68"')
        host_only = host_only.replace('wasmtime = { version = "=51.0.2"', 'wasmtime = { version = "=51.0.3"')
        manifest.write_text(host_only)
        # A new host dependency or a revised host entry point is never built
        # by the old guest selection. Resolution still sees the old manifest.
        desktop = root / "apps/desktop/Cargo.toml"
        desktop.write_text('[package]\nname = "host-next"\n')
        (root / "apps/desktop/src/main.rs").write_bytes(b'compile_error!("never compiled");')
        with source.workspace(root) as stage:
            self.assertNotEqual(desktop.read_bytes(), (stage / "apps/desktop/Cargo.toml").read_bytes())
            self.assertEqual((stage / "Cargo.toml").read_bytes(), (root / source.SNAPSHOT / "Cargo.toml").read_bytes())
        for setting, change in (('lto = "thin"', 'lto = "off"'), ('resolver = "2"', 'resolver = "3"'),
                                ('anyhow = "1"', 'anyhow = "2"')):
            with self.subTest(setting=setting):
                self.assertIn(setting, original)
                manifest.write_text(original.replace(setting, change))
                self.reject(root)

    def test_current_vendor_lock_must_cover_the_original_guest_dependencies(self):
        root = self.copy()
        lock = root / "Cargo.lock"
        original = lock.read_text()
        packages = tomllib.loads(original)["package"]
        for name in ("wasmtime", "anyhow"):
            checksum = next(p["checksum"] for p in packages if p["name"] == name)
            lock.write_text(original.replace(checksum, "0" * 64))
            if name == "wasmtime":
                with source.workspace(root) as stage:
                    self.assertEqual(digest(stage / "Cargo.lock"), digest(root / source.SNAPSHOT / "Cargo.lock"))
            else:
                self.reject(root)
        lock.write_bytes(b"")
        self.reject(root)

    def test_offline_vendor_config_is_not_a_source_override_or_network_fallback(self):
        root = self.copy()
        config = root / ".cargo/config.toml"
        config.parent.mkdir()
        config.write_text('[build]\nrustc-wrapper = "other"\n')
        self.reject(root)
        config.write_text('[source.crates-io]\nreplace-with = "vendored-sources"\n'
                          '[source.vendored-sources]\ndirectory = "rust-vendor"\n')
        self.reject(root)
        (root / "rust-vendor").mkdir()
        with source.workspace(root) as stage:
            self.assertFalse((stage / ".cargo").exists())
        with patch.object(source.subprocess, "run") as child:
            with self.assertRaisesRegex(ValueError, "Cold source"):
                source.run(options(output=root / "out", check=False, container=True), root)
            child.assert_not_called()
        config.with_name("config").write_bytes(b"")
        self.reject(root)

    def test_changed_staging_and_aliased_output_are_rejected(self):
        with self.assertRaisesRegex(ValueError, "Isolated official input changed"):
            with source.workspace() as stage:
                (stage / "Cargo.lock").write_bytes(b"changed")
        if sys.platform != "win32":
            link = self.directory() / "alias"
            link.symlink_to(source.ROOT / "Resources", target_is_directory=True)
            with patch.object(source.subprocess, "run") as child:
                with self.assertRaises(ValueError):
                    source.run(options(check=False, output=link / "new"))
                child.assert_not_called()

    def test_failed_build_or_incomplete_fresh_output_cannot_be_published(self):
        output = self.directory() / "export"
        previous = (source.ROOT / source.PLUGINS / "index.json").read_bytes()

        def child(command, *, cwd, env, check, stdout):
            self.assertEqual(command[:4], [sys.executable, "-I", "-B", str(cwd / source.BUILDER)])
            self.assertTrue(check)
            self.assertEqual(env["RUSTUP_AUTO_INSTALL"], "0")
            self.assertEqual(env["RUSTUP_TOOLCHAIN"], "1.100.0")
            self.assertEqual(stdout, subprocess.PIPE)
            self.assertEqual(command[command.index("--backend") + 1], "container")
            self.assertIn("--verify-embedded", command)
            self.assertNotIn("--no-build", command)
            fresh = Path(command[command.index("--output") + 1])
            self.assertEqual(fresh.parent, cwd.parent)
            self.assertNotEqual(fresh, output)
            fresh.mkdir()
            (fresh / "index.json").write_bytes(previous)
            if failed:
                raise subprocess.CalledProcessError(7, command)
            return subprocess.CompletedProcess(command, 0, previous)

        for failed in (True, False):
            with self.subTest(failed=failed), patch.object(source.subprocess, "run", side_effect=child) as runner:
                with self.assertRaises(subprocess.CalledProcessError if failed else ValueError):
                    source.run(options(check=False, output=output, container=True))
                runner.assert_called_once()
                self.assertFalse(output.exists())

    def test_verified_directory_must_stay_independent_and_unchanged(self):
        parent = self.directory()
        out = parent / "out"
        verified = parent / "independent"
        verified.mkdir()
        for name in source._inventory(source.ROOT)["artifacts"]:
            shutil.copyfile(source.ROOT / source.PLUGINS / name, verified / name)
        args = options(check=False, verify_embedded=True, output=out, no_build=True)
        index = verified / "index.json"

        def change(command, **kwargs):
            self.assertEqual(command[command.index("--verified-dir") + 1], str(verified))
            self.assertIn("--no-build", command)
            old = index.read_bytes()
            index.write_bytes(old + b" ")
            return subprocess.CompletedProcess(command, 0, old)

        with patch.dict(os.environ, {"IRIS_VERIFIED_OFFICIAL_PLUGINS": str(verified)}), \
                patch.object(source.sys, "platform", "darwin"), \
                patch.object(source.subprocess, "run", side_effect=change) as runner:
            with self.assertRaises(ValueError):
                source.run(options(check=False, output=verified, verify_embedded=True, no_build=True))
            runner.assert_not_called()
            with self.assertRaisesRegex(ValueError, "Changed official input"):
                source.run(args)
            runner.assert_called_once()
            with self.assertRaisesRegex(ValueError, "Changed official input"):
                source.run(args)
            runner.assert_called_once()
            self.assertFalse(out.exists())

    def test_export_never_overwrites_another_version(self):
        path = self.directory() / "out"
        source._export(path, {"test.bin": b"one"})
        source._export(path, {"test.bin": b"one"})
        with self.assertRaises(ValueError):
            source._export(path, {"test.bin": b"two"})
        self.assertEqual((path / "test.bin").read_bytes(), b"one")


if __name__ == "__main__":
    unittest.main()
