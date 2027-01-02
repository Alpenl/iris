#!/usr/bin/env python3
import ast
import base64
import contextlib
from fnmatch import fnmatchcase
import hashlib
from importlib.util import module_from_spec, spec_from_file_location
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import types
import unittest
from unittest.mock import Mock, patch
import urllib.error
import zipfile

sys.dont_write_bytecode = True
RELEASE_DIR = Path(__file__).resolve().parent / "release"
sys.path.insert(0, str(RELEASE_DIR.parent))
sys.path.insert(0, str(RELEASE_DIR))

import package  # noqa: E402
import community_plugins  # noqa: E402
import plugin_rollback  # noqa: E402
import plugin_sdk  # noqa: E402
from release_notes import changes_for_version  # noqa: E402

_payload_spec = spec_from_file_location("verify_payload", RELEASE_DIR / "verify_payload.py")
verify_payload = module_from_spec(_payload_spec)
_payload_spec.loader.exec_module(verify_payload)

_verify_spec = spec_from_file_location("verify_media", RELEASE_DIR / "verify-media.py")
verify_media = module_from_spec(_verify_spec)
_verify_spec.loader.exec_module(verify_media)

import official_source
# Exercise the original packager, including synthetic manifests and Wasm
# from the existing negative tests, only after validating all replay inputs.
with official_source.workspace() as frozen:
    _official_spec = spec_from_file_location("official_plugins", frozen / official_source.BUILDER)
    official_plugins = module_from_spec(_official_spec)
    _official_spec.loader.exec_module(official_plugins)

_installer_spec = spec_from_file_location("check_windows_installer", RELEASE_DIR.parent / "check-windows-installer.py")
check_windows_installer = module_from_spec(_installer_spec)
_installer_spec.loader.exec_module(check_windows_installer)

_ci_spec = spec_from_file_location("run_plugin_v2_ci", RELEASE_DIR.parent / "run-plugin-v2-ci.py")
run_plugin_v2_ci = module_from_spec(_ci_spec)
_ci_spec.loader.exec_module(run_plugin_v2_ci)

_check_spec = spec_from_file_location("check_project", RELEASE_DIR.parent / "check-project.py")
check_project = module_from_spec(_check_spec)
_check_spec.loader.exec_module(check_project)

_webp_spec = spec_from_file_location("make_webp_test_media", RELEASE_DIR.parent / "make-webp-test-media.py")
make_webp_test_media = module_from_spec(_webp_spec)
_webp_spec.loader.exec_module(make_webp_test_media)

_fetch_sdk_spec = spec_from_file_location("fetch_media_sdk", RELEASE_DIR / "fetch-media-sdk.py")
fetch_media_sdk = module_from_spec(_fetch_sdk_spec)
_fetch_sdk_spec.loader.exec_module(fetch_media_sdk)

_build_media_spec = spec_from_file_location("build_media", RELEASE_DIR / "build-media.py")
build_media = module_from_spec(_build_media_spec)
_build_media_spec.loader.exec_module(build_media)


class OfficialPluginVerificationTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.embedded = self.root / "Resources/Plugins"
        for name in ("guides", "webdav"):
            crate = self.root / "crates" / f"iris-plugin-{name}"
            crate.mkdir(parents=True)
            (crate / "plugin.json").write_text(json.dumps({
                "id": f"iris.{name}", "version": "0.0.2", "protocol": 2, "abi": 2, "entry": "plugin.wasm",
            }), encoding="utf-8", newline="\n")
            wasm = self.root / "target/wasm32-unknown-unknown/release" / f"iris_plugin_{name}.wasm"
            wasm.parent.mkdir(parents=True, exist_ok=True)
            wasm.write_bytes(b"\x00asm\x01\x00\x00\x00")

    def invoke(self, *args, build=False, env_override=None):
        options = [] if build else ["--no-build"]
        patched_env = os.environ.copy()
        patched_env.pop("CARGO_TARGET_DIR", None)
        if env_override:
            patched_env.update(env_override)
        with patch.dict(os.environ, patched_env, clear=True), \
             patch.object(official_plugins, "ROOT", self.root), \
             patch.object(official_plugins, "source_hash", return_value="current-source"), \
             patch.object(sys, "argv", ["build-official-plugins.py", *options, *map(str, args)]), \
             contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            official_plugins.main()

    def snapshot(self):
        return {p.name: p.read_bytes() for p in self.embedded.iterdir()}

    def test_rollback_uses_verified_release_history_with_gaps(self):
        page = "## [v0.0.43]\n## [v0.0.45]\n## [v0.0.46]\n"
        prior = ["v0.0.43", "v0.0.45"]
        tags = plugin_rollback.historical_tags
        self.assertEqual(tags("0.0.46", page, prior[::-1] + ["media-sdk-v1"]), prior)
        for published in ([], prior[:1], prior[1:], prior + ["v0.0.44"], prior * 2):
            with self.subTest(published=published), self.assertRaises(ValueError):
                tags("0.0.46", page, published)
        with self.assertRaises(FileNotFoundError):
            plugin_rollback.build_index("0.0.44", Mock(side_effect=FileNotFoundError()))

    def test_release_recovery_pins_are_exact_and_cover_prior_builds(self):
        for path in (self.root / "crates").glob("*/plugin.json"):
            manifest = json.loads(path.read_bytes())
            manifest["api_version"] = "0.0.3"
            path.write_text(json.dumps(manifest), encoding="utf-8")
        self.invoke("--output", self.embedded)
        first = self.snapshot()
        wasm = self.root / "target/wasm32-unknown-unknown/release/iris_plugin_webdav.wasm"
        wasm.write_bytes(wasm.read_bytes() + b"\x00\x02\x01x")
        self.invoke("--output", self.embedded)
        second = self.snapshot()
        releases = {"v0.0.43": first, "v0.0.44": second, "v0.0.45": second}
        expected = plugin_rollback.build_index("0.0.46", lambda tag, name: releases[tag][name], self.embedded)
        self.assertEqual(len(json.loads(expected)["packages"]), 3)
        # A new archive is checked, never authorized for recovery prematurely.
        history = lambda tag, name: first[name]
        past = plugin_rollback.build_index("0.0.44", history, self.embedded)
        self.assertEqual(json.loads(past)["packages"], json.loads(first["index.json"])["packages"])
        index = json.loads(second["index.json"])
        item = index["packages"][0]
        archive = self.embedded / item["file"]
        with zipfile.ZipFile(archive, "a") as package_file:
            package_file.comment = b"repacked"
        with self.assertRaisesRegex(ValueError, "archive digest"):
            plugin_rollback.build_index("0.0.44", history, self.embedded)
        item["sha256"] = hashlib.sha256(archive.read_bytes()).hexdigest()
        (self.embedded / "index.json").write_text(json.dumps(index), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "ambiguous recovery archive"):
            plugin_rollback.build_index("0.0.44", history, self.embedded)
        for name, data in second.items():
            (self.embedded / name).write_bytes(data)
        path = self.root / "recovery.json"
        path.write_bytes(expected)
        plugin_rollback.check_index(expected, path)
        path.write_bytes(second["index.json"])
        with self.assertRaisesRegex(ValueError, "recovery index"):
            plugin_rollback.check_index(expected, path)
        for field in ("sha256", "content_sha256", "version"):
            index = json.loads(first["index.json"])
            index["packages"][0][field] = "0" * 64
            invalid = {**first, "index.json": json.dumps(index).encode()}
            with self.subTest(field=field), self.assertRaises(ValueError):
                plugin_rollback.build_index("0.0.44", lambda tag, name: invalid[name], self.embedded)
        workflow = (RELEASE_DIR.parents[1] / ".github/workflows/release-build.yml").read_text(encoding="utf-8")
        gate = workflow.split("- name: Enforce release gate", 1)[1].split("\n  official-plugins:", 1)[0]
        self.assertIn('scripts/release/plugin_rollback.py --version "$VERSION"', gate)
        self.assertIn('--published-tags "$RUNNER_TEMP/published-tags"', gate)
        self.assertNotIn("--write", gate)

    def test_verification_compares_independent_output_and_preserves_stale_embedded_bytes(self):
        self.invoke("--output", self.embedded)
        self.invoke("--verify-embedded")  # identical, independently packaged build
        index_path = self.embedded / "index.json"
        index = json.loads(index_path.read_text(encoding="utf-8"))
        index["source_sha256"] = "stale-source"
        index_path.write_text(json.dumps(index), encoding="utf-8", newline="\n")
        before = self.snapshot()
        with self.assertRaisesRegex(AssertionError, "stale"):
            self.invoke("--verify-embedded")
        self.assertEqual(self.snapshot(), before)

    def test_source_stamp_covers_only_the_plugin_dependency_closure(self):
        def lock(host_version="1.0.0", leaf_checksum="aa"):
            return f"""version = 4

[[package]]
name = "plugin"
version = "0.1.0"
dependencies = ["dep 1.0.0", "leaf"]

[[package]]
name = "dep"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "11"

[[package]]
name = "dep"
version = "2.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "22"

[[package]]
name = "leaf"
version = "0.3.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{leaf_checksum}"

[[package]]
name = "host"
version = "{host_version}"
dependencies = ["dep 2.0.0 (registry+https://github.com/rust-lang/crates.io-index)"]
"""

        closure = json.loads(official_plugins.lock_closure(lock(), ["plugin"]))
        self.assertEqual(
            [(p["name"], p["version"]) for p in closure["package"]],
            [("dep", "1.0.0"), ("leaf", "0.3.0"), ("plugin", "0.1.0")],
        )
        base = official_plugins.lock_closure(lock(), ["plugin"])
        self.assertEqual(official_plugins.lock_closure(lock(host_version="9.0.0"), ["plugin"]), base)
        self.assertNotEqual(official_plugins.lock_closure(lock(leaf_checksum="bb"), ["plugin"]), base)
        self.assertEqual(official_plugins.lock_closure(lock().replace("\n", "\r\n"), ["plugin"]), base)
        with self.assertRaisesRegex(AssertionError, "exactly one package"):
            official_plugins.lock_closure(lock(), ["dep"])

    def test_source_hash_isolates_host_root_cargo_sections_and_tracks_plugin_affecting_inputs(self):
        # Build a realistic miniature workspace tree matching OFFICIAL_SOURCE_CRATES.
        (self.root / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.100.0"\n', encoding="utf-8", newline="\n")
        (self.root / "scripts").mkdir(parents=True, exist_ok=True)
        shutil.copy2(Path(__file__).resolve().parent / "build-official-plugins.py", self.root / "scripts/build-official-plugins.py")

        def write_root_cargo(
            *,
            version="0.0.25",
            resolver="2",
            rust_version="1.100",
            extra_members='"crates/iris", "crates/iris-plugin-host"',
            default_members='"crates/iris"',
            host_deps='gpui = { version = "=0.3.0", default-features = false }\n',
            anyhow_spec='"1"',
            lints='[workspace.lints.clippy]\ndbg_macro = "deny"\n',
            dev_profile='[profile.dev]\ndebug = 0\n',
            release_profile='[profile.release]\ndebug = "line-tables-only"\nlto = "thin"\n',
            extra_sections="",
            comment="",
        ):
            content = (
                f"{comment}[workspace]\n"
                f'resolver = "{resolver}"\n'
                f'members = ["crates/iris-api", "crates/iris-plugin-sdk", "crates/iris-plugin-guides", "crates/iris-plugin-webdav", {extra_members}]\n'
                f"default-members = [{default_members}]\n\n"
                "[workspace.package]\n"
                f'version = "{version}"\n'
                'edition = "2024"\n'
                f'rust-version = "{rust_version}"\n'
                "publish = false\n"
                'license = "MIT OR Apache-2.0"\n\n'
                "[workspace.dependencies]\n"
                f"{host_deps}"
                f"anyhow = {anyhow_spec}\n\n"
                f"{lints}\n"
                f"{dev_profile}\n"
                f"{release_profile}"
                f"{extra_sections}"
            )
            (self.root / "Cargo.toml").write_text(content, encoding="utf-8", newline="\n")

        write_root_cargo()
        manifests = {
            "iris-api": '[package]\nname = "iris-api"\nversion = "0.0.1"\n[dependencies]\nserde = "1"\n',
            "iris-plugin-sdk": '[package]\nname = "iris-plugin-sdk"\nversion = "0.0.1"\n[dependencies]\niris-api = { path = "../iris-api" }\n',
            "iris-plugin-guides": '[package]\nname = "iris-plugin-guides"\nversion = "0.1.0"\nrust-version.workspace = true\n[dependencies]\niris-plugin-sdk = { path = "../iris-plugin-sdk" }\n',
            "iris-plugin-webdav": '[package]\nname = "iris-plugin-webdav"\nversion = "0.1.0"\nrust-version.workspace = true\n[dependencies]\niris-plugin-sdk = { path = "../iris-plugin-sdk" }\nanyhow.workspace = true\n',
        }
        for crate_name, cargo_toml in manifests.items():
            cdir = self.root / "crates" / crate_name
            (cdir / "src").mkdir(parents=True, exist_ok=True)
            (cdir / "Cargo.toml").write_text(cargo_toml, encoding="utf-8", newline="\n")
            (cdir / "src/lib.rs").write_text("pub fn entry() {}\n", encoding="utf-8", newline="\n")

        (self.root / "Cargo.lock").write_text(
            'version = 4\n\n'
            '[[package]]\nname = "anyhow"\nversion = "1.0.95"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\nchecksum = "11"\n\n'
            '[[package]]\nname = "serde"\nversion = "1.0.210"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\nchecksum = "22"\n\n'
            '[[package]]\nname = "iris-api"\nversion = "0.0.1"\ndependencies = ["serde"]\n\n'
            '[[package]]\nname = "iris-plugin-sdk"\nversion = "0.0.1"\ndependencies = ["iris-api"]\n\n'
            '[[package]]\nname = "iris-plugin-guides"\nversion = "0.1.0"\ndependencies = ["iris-plugin-sdk"]\n\n'
            '[[package]]\nname = "iris-plugin-webdav"\nversion = "0.1.0"\ndependencies = ["anyhow", "iris-plugin-sdk"]\n',
            encoding="utf-8",
            newline="\n",
        )

        with patch.object(official_plugins, "ROOT", self.root):
            baseline_hash = official_plugins.source_hash()
            # Package with real source_hash and verify --check passes even when the parent
            # shell sets CARGO_TARGET_DIR to an unrelated empty directory (#79).
            empty_target = self.root / "external-empty-target"
            empty_target.mkdir()
            with patch.dict(os.environ, {}, clear=False):
                os.environ.pop("CARGO_TARGET_DIR", None)
                with patch.object(sys, "argv", ["build-official-plugins.py", "--no-build", "--output", str(self.embedded)]), \
                     contextlib.redirect_stdout(io.StringIO()):
                    official_plugins.main()
                official_plugins.check(self.embedded)
                with patch.object(sys, "argv", ["build-official-plugins.py", "--check", "--output", str(self.embedded)]), \
                     contextlib.redirect_stdout(io.StringIO()):
                    official_plugins.main()

            with patch.dict(os.environ, {"CARGO_TARGET_DIR": str(empty_target)}, clear=False):
                self.assertEqual(os.environ.get("CARGO_TARGET_DIR"), str(empty_target))
                self.assertEqual(official_plugins.source_hash(), baseline_hash)
                official_plugins.check(self.embedded)
                with patch.object(sys, "argv", ["build-official-plugins.py", "--check", "--output", str(self.embedded)]), \
                     contextlib.redirect_stdout(io.StringIO()):
                    official_plugins.main()
                # Confirm CARGO_TARGET_DIR is genuinely active (not stripped) by proving
                # --no-build fails to locate prebuilt .wasm files in the empty target dir.
                with patch.object(sys, "argv", ["build-official-plugins.py", "--no-build", "--output", str(self.embedded)]), \
                     contextlib.redirect_stdout(io.StringIO()), \
                     contextlib.redirect_stderr(io.StringIO()):
                    with self.assertRaises((AssertionError, FileNotFoundError, SystemExit)):
                        official_plugins.main()

            # 1. Host-only changes in root Cargo.toml (including host version bumps) must NOT invalidate source_hash or --check.
            write_root_cargo(
                version="0.0.26",
                extra_members='"crates/iris-base", "crates/iris-app", "crates/iris"',
                default_members='"crates/iris", "crates/iris-app"',
                host_deps='gpui = "=0.3.0"\nwasmtime = "=51.0.0"\nlog = "0.4"\n',
                lints='[workspace.lints.clippy]\ntodo = "deny"\nallow_attributes = "warn"\n',
                dev_profile='[profile.dev]\ndebug = 2\n',
                comment="# Host-side workspace refactor comment\n",
            )
            self.assertEqual(official_plugins.source_hash(), baseline_hash)
            official_plugins.check(self.embedded)
            # CRLF line endings in root Cargo.toml must also preserve source_hash.
            raw_cargo = (self.root / "Cargo.toml").read_bytes()
            (self.root / "Cargo.toml").write_bytes(raw_cargo.replace(b"\n", b"\r\n"))
            self.assertEqual(official_plugins.source_hash(), baseline_hash)

            # 2. Plugin-affecting changes MUST change source_hash and fail --check as stale.
            mutations = [
                ("resolver", lambda: write_root_cargo(resolver="3")),
                ("workspace.package", lambda: write_root_cargo(rust_version="1.101")),
                ("inherited anyhow features", lambda: write_root_cargo(anyhow_spec='{ version = "1", features = ["backtrace"] }')),
                ("profile.release", lambda: write_root_cargo(release_profile='[profile.release]\ndebug = "line-tables-only"\nlto = "fat"\n')),
                (
                    "profile.release subtable",
                    lambda: write_root_cargo(
                        release_profile='[profile.release]\ndebug = "line-tables-only"\nlto = "thin"\n[profile.release.package."*"]\nopt-level = "z"\n'
                    ),
                ),
                ("patch section", lambda: write_root_cargo(extra_sections='\n[patch.crates-io]\nanyhow = { path = "vendor/anyhow" }\n')),
                ("replace section", lambda: write_root_cargo(extra_sections='\n[replace]\n"anyhow:1.0.95" = { path = "vendor/anyhow" }\n')),
            ]
            for label, mutate in mutations:
                with self.subTest(mutation=label):
                    mutate()
                    self.assertNotEqual(official_plugins.source_hash(), baseline_hash)
                    with self.assertRaisesRegex(AssertionError, "stale"):
                        official_plugins.check(self.embedded)
            write_root_cargo()
            self.assertEqual(official_plugins.source_hash(), baseline_hash)

            # 3. Adding `.cargo/config.toml` or editing `iris-api` must also invalidate source_hash.
            cargo_cfg = self.root / ".cargo/config.toml"
            cargo_cfg.parent.mkdir(parents=True, exist_ok=True)
            cargo_cfg.write_text('[build]\nrustflags = ["-C", "opt-level=3"]\n', encoding="utf-8", newline="\n")
            self.assertNotEqual(official_plugins.source_hash(), baseline_hash)
            cargo_cfg.unlink()
            self.assertEqual(official_plugins.source_hash(), baseline_hash)

            api_lib = self.root / "crates/iris-api/src/lib.rs"
            api_lib.write_text("pub fn entry() { let _ = 42; }\n", encoding="utf-8", newline="\n")
            self.assertNotEqual(official_plugins.source_hash(), baseline_hash)

    def test_index_json_uses_lf_and_check_rejects_crlf(self):
        self.invoke("--output", self.embedded)
        index_path = self.embedded / "index.json"
        raw = index_path.read_bytes()
        self.assertNotIn(b"\r", raw)
        self.assertTrue(raw.endswith(b"\n"))
        index_path.write_bytes(raw.replace(b"\n", b"\r\n"))
        with self.assertRaisesRegex(AssertionError, "LF"):
            self.invoke("--check", "--output", self.embedded)

    def test_respects_external_cargo_target_dir_clears_rustflags_and_remaps_all_homes(self):
        external_target = self.root / "custom-target"
        fake_cargo = self.root / "cargo-home"
        fake_rustup = self.root / "rustup-home"
        fake_sysroot = fake_rustup / "toolchains/1.100.0"
        for d in (fake_cargo, fake_rustup, fake_sysroot):
            d.mkdir(parents=True, exist_ok=True)
        for name in ("guides", "webdav"):
            wasm = external_target / "wasm32-unknown-unknown/release" / f"iris_plugin_{name}.wasm"
            wasm.parent.mkdir(parents=True, exist_ok=True)
            wasm.write_bytes(b"\x00asm\x01\x00\x00\x00ext")
            # Remove workspace target wasm so packaging proves it reads from CARGO_TARGET_DIR.
            (self.root / "target/wasm32-unknown-unknown/release" / f"iris_plugin_{name}.wasm").unlink()
        with patch.object(official_plugins, "_rustc_sysroot", return_value=fake_sysroot), \
             patch.object(official_plugins.subprocess, "run") as run_mock:
            self.invoke(
                "--native-host",
                "--output",
                self.embedded,
                build=True,
                env_override={
                    "CARGO_TARGET_DIR": str(external_target),
                    "CARGO_HOME": str(fake_cargo),
                    "RUSTUP_HOME": str(fake_rustup),
                    "RUSTFLAGS": "-C target-feature=+crt-static",
                },
            )
            run_mock.assert_called_once()
            build_env = run_mock.call_args.kwargs["env"]
            self.assertEqual(build_env["CARGO_TARGET_DIR"], str(external_target))
            self.assertNotIn("RUSTFLAGS", build_env)
            self.assertEqual(build_env["CARGO_PROFILE_RELEASE_STRIP"], "symbols")
            remaps = build_env["CARGO_ENCODED_RUSTFLAGS"].split("\x1f")
            self.assertTrue(any(r.endswith("=/iris") for r in remaps))
            self.assertTrue(any(r.endswith("=/cargo") for r in remaps))
            self.assertTrue(any(r.endswith("=/cargo/deps") for r in remaps))
            self.assertTrue(any(r.endswith("=/rustup") for r in remaps))
            self.assertTrue(any(r.endswith("=/rustup-sysroot") for r in remaps))
            if official_plugins._is_windows_host():
                self.assertTrue(remaps[-1].startswith("@") and "official-plugin-remap-" in remaps[-1])
        with zipfile.ZipFile(self.embedded / "iris.guides.irisplugin") as archive:
            self.assertEqual(archive.read("plugin.wasm"), b"\x00asm\x01\x00\x00\x00ext")

    def test_container_backend_pins_linux_amd64_image_and_verified_dir_checks_raw_bytes(self):
        self.invoke("--output", self.embedded)
        fresh = self.root / "fresh-verified"
        shutil.copytree(self.embedded, fresh)
        out = self.root / "native-verify-out"
        with patch.object(official_plugins, "_is_linux_x86_64", return_value=False), \
             patch.object(official_plugins.subprocess, "run") as run_mock:
            self.invoke(
                "--verify-embedded",
                "--output",
                out,
                build=True,
                env_override={"IRIS_VERIFIED_OFFICIAL_PLUGINS": str(fresh)},
            )
            run_mock.assert_called_once()

        # Tampering archive metadata bytes in verified-dir must fail even if index.json was not changed on embedded.
        tampered = fresh / "iris.guides.irisplugin"
        tampered.write_bytes(tampered.read_bytes() + b"\x00")
        with patch.object(official_plugins, "_is_linux_x86_64", return_value=False):
            with self.assertRaisesRegex(AssertionError, "mismatch|differ"):
                self.invoke(
                    "--verify-embedded",
                    "--output",
                    out,
                    env_override={"IRIS_VERIFIED_OFFICIAL_PLUGINS": str(fresh)},
                )

        # Container backend invokes docker/podman with --platform linux/amd64 and pinned SHA-256 image.
        with patch.object(official_plugins, "_find_container_runtime", return_value="/usr/bin/docker"), \
             patch.object(official_plugins.subprocess, "run") as docker_mock:
            self.invoke("--container", "--output", out, build=True)
            cmd = docker_mock.call_args.args[0]
            self.assertEqual(cmd[:5], ["/usr/bin/docker", "run", "--rm", "--platform", "linux/amd64"])
            self.assertIn(official_plugins.PINNED_LINUX_IMAGE, cmd)

    def test_rejects_host_path_leaks_in_built_or_embedded_wasm(self):
        wasm = self.root / "target/wasm32-unknown-unknown/release/iris_plugin_guides.wasm"
        for leaked in (
            b"\x00asm\x01\x00\x00\x00C:\\Users\\alice\\.cargo\\registry\\src\\lib.rs",
            b"\x00asm\x01\x00\x00\x00/Users/bob/.rustup/toolchains/lib.rs",
            b"\x00asm\x01\x00\x00\x00/home/runner/.cargo/registry/lib.rs",
            b"\x00asm\x01\x00\x00\x00" + str(self.root).encode("utf-8") + b"/crates/lib.rs",
        ):
            with self.subTest(leaked=leaked):
                wasm.write_bytes(leaked)
                with self.assertRaisesRegex(RuntimeError, "leaked"):
                    self.invoke("--output", self.embedded)

    def test_rejects_official_capability_and_network_expansion(self):
        guides_manifest = self.root / "crates/iris-plugin-guides/plugin.json"
        guides_manifest.write_text(json.dumps({
            "id": "iris.guides", "version": "0.0.2", "protocol": 2, "abi": 2,
            "entry": "plugin.wasm", "permissions": ["ui_overlay", "ui_overlay"],
        }), encoding="utf-8", newline="\n")
        with self.assertRaisesRegex(AssertionError, "duplicate permissions"):
            self.invoke("--output", self.embedded)
        guides_manifest.write_text(json.dumps({
            "id": "iris.guides", "version": "0.0.2", "protocol": 2, "abi": 2,
            "entry": "plugin.wasm", "permissions": ["ui_overlay", "net_tcp"],
        }), encoding="utf-8", newline="\n")
        with self.assertRaisesRegex(AssertionError, "expanded permissions"):
            self.invoke("--output", self.embedded)
        guides_manifest.write_text(json.dumps({
            "id": "iris.guides", "version": "0.0.2", "protocol": 2, "abi": 2,
            "entry": "plugin.wasm", "permissions": ["ui_overlay"], "network": {"net_public": True},
        }), encoding="utf-8", newline="\n")
        with self.assertRaisesRegex(AssertionError, "network declaration"):
            self.invoke("--output", self.embedded)

    def test_verification_enforces_byte_equality_and_manifest_checks_on_all_hosts(self):
        self.invoke("--output", self.embedded)
        before = self.snapshot()
        wasm = self.root / "target/wasm32-unknown-unknown/release/iris_plugin_webdav.wasm"
        orig_wasm = wasm.read_bytes()
        wasm.write_bytes(orig_wasm + b"/iris/crates/iris-api/src/v2/integer.rs")
        for is_win in (True, False):
            with patch.object(official_plugins, "_is_windows_host", return_value=is_win):
                with self.assertRaisesRegex(AssertionError, "differs"):
                    self.invoke("--verify-embedded")
        wasm.write_bytes(orig_wasm)
        for is_win in (True, False):
            with patch.object(official_plugins, "_is_windows_host", return_value=is_win):
                self.invoke("--verify-embedded")
        # Changing source manifest without rebuilding embedded bundle is rejected before byte check.
        webdav_manifest = self.root / "crates/iris-plugin-webdav/plugin.json"
        webdav_manifest.write_text(json.dumps({
            "id": "iris.webdav", "version": "0.0.2", "protocol": 2, "abi": 2,
            "entry": "plugin.wasm", "permissions": ["media_source"],
        }), encoding="utf-8", newline="\n")
        with self.assertRaisesRegex(AssertionError, "plugin.json differs"):
            self.invoke("--verify-embedded")
        self.assertEqual(self.snapshot(), before)

    def test_in_place_verification_fails_before_building_or_mutating_embedded_packages(self):
        self.invoke("--output", self.embedded)
        before = self.snapshot()
        alias = self.embedded / ".." / "Plugins"
        with patch.object(official_plugins.subprocess, "run") as build:
            with self.assertRaises(SystemExit) as error:
                self.invoke("--verify-embedded", "--output", alias, build=True)
            self.assertEqual(error.exception.code, 2)
            build.assert_not_called()
        self.assertEqual(self.snapshot(), before)

    def test_release_uses_the_isolated_output_verify_directory(self):
        out = self.root / "dist-out"
        with patch.object(package, "run") as run:
            package.verify_official_plugins({}, out)
        self.assertEqual(run.call_args.args, ([
            sys.executable, "-B", package.ROOT / "scripts/build-official-plugins.py",
            "--verify-embedded", "--output", str(out / "official-plugin-verify"),
        ], package.ROOT, {}))


class CommunityPluginTests(unittest.TestCase):
    def test_staging_requires_complete_unchanged_public_inventory(self):
        entries = [{"id": "test.a"}, {"id": "test.b"}]
        candidate = {"schema_version": 2, "entries": entries}
        for schema in (1, 2):
            live = {"schema_version": schema, "entries": entries}
            self.assertEqual(community_plugins.verified_entries(candidate, live), entries)
            for altered in ([], entries[:1], entries + [{"id": "test.c"}],
                            [entries[0], {"id": "test.b", "dependencies": []}]):
                with self.assertRaises(ValueError):
                    community_plugins.verified_entries(candidate, {**live, "entries": altered})
        for invalid in (True, 0, 2.0, 3, None):
            with self.assertRaises(ValueError):
                community_plugins.verified_entries(candidate, {**candidate, "schema_version": invalid})
        with self.assertRaises(ValueError):
            community_plugins.verified_entries({**candidate, "schema_version": 1}, candidate)
        duplicate = {"schema_version": 2, "entries": [{"id": "a"}, {"id": "A"}]}
        with self.assertRaises(ValueError):
            community_plugins.verified_entries(duplicate, duplicate)

    def test_real_archive_identity_hash_and_api_are_all_required(self):
        entry = {"id": "test.theme", "github_spec": "community/theme", "api_version": "0.0.3"}
        data = io.BytesIO()
        with zipfile.ZipFile(data, "w") as archive:
            archive.writestr("plugin.json", json.dumps({"api_version": "0.0.3"}))
        raw = data.getvalue()
        sums = f"{hashlib.sha256(raw).hexdigest()}  test.theme-v1.2.3.irisplugin".encode()
        report = {"ok": True, "plugin_id": "test.theme", "version": "1.2.3", "api_version": "0.1.0"}
        with tempfile.TemporaryDirectory() as tmp, patch.object(community_plugins, "fetch") as fetch, patch.object(
            subprocess, "run"
        ) as run:
            def check(payload=raw, result=report, **changes):
                fetch.side_effect = [sums, payload]
                run.return_value = subprocess.CompletedProcess([], 0, json.dumps(result))
                community_plugins.check_entry({**entry, **changes}, Path("iris"), "0.0.43", Path(tmp))

            check()
            self.assertIn("--check-plugin-archive", run.call_args.args[0])
            with self.assertRaisesRegex(ValueError, "SHA256SUMS"):
                check(payload=raw + b"changed")
            with self.assertRaisesRegex(ValueError, "API differ"):
                check(api_version="0.0.2")
            with self.assertRaisesRegex(ValueError, "dependencies differ"):
                check(dependencies=[{"id": "different.plugin"}])
            with self.assertRaisesRegex(ValueError, "must declare api_version"):
                check(api_version=None)
            with self.assertRaisesRegex(ValueError, "newer Iris"):
                check(min_iris_version="0.0.44")
            with self.assertRaisesRegex(ValueError, "invalid min_iris_version"):
                check(min_iris_version="not-semver")
            for mismatch in ({"ok": False}, {"plugin_id": "other"}, {"version": "1.2.4"}):
                with self.assertRaisesRegex(ValueError, "host rejected"):
                    check(result={**report, **mismatch})


class PluginRuntimeTests(unittest.TestCase):
    def current_receipt(self):
        index = json.loads((package.ROOT / "Resources/Plugins/index.json").read_text(encoding="utf-8"))
        plugins = [
            {"plugin": row["id"], "content_sha256": row["content_sha256"]}
            for row in reversed(index["packages"])
        ]
        return {"status": "ok", "protocol": 2, "abi": 2, "plugins": plugins}

    def test_staged_host_must_execute_both_official_plugins_with_current_abi(self):
        receipt = self.current_receipt()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for windows in (False, True):
                with patch.object(package.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, json.dumps(receipt), "")) as run:
                    package.check_plugin_runtime(root, windows, root)
                    self.assertEqual(run.call_args.args[0][0], str(root / ("iris.exe" if windows else "Contents/MacOS/iris")))
                    self.assertTrue(run.call_args.kwargs["check"])
                    self.assertEqual(run.call_args.kwargs["timeout"], 180)
                    self.assertEqual(run.call_count, 2)
                    self.assertEqual(run.call_args_list[0].args[0][1:], ["--version"])
                    self.assertEqual(run.call_args_list[0].kwargs["timeout"], 30)
            run_plugin_v2_ci.verify_runtime_receipt(receipt)
            a, b = receipt["plugins"]
            record = root / "plugin-runtime-check.json"
            for bad in (
                {**receipt, "abi": 1}, {**receipt, "protocol": 1}, {**receipt, "status": "failed"},
                {**receipt, "plugins": [a]}, {**receipt, "plugins": [a, a]},
                {**receipt, "plugins": [a, {"plugin": b["plugin"]}]},
                {**receipt, "plugins": [a, {**b, "content_sha256": "0" * 64}]},
                {**receipt, "plugins": [{**a, "content_sha256": b["content_sha256"]},
                                       {**b, "content_sha256": a["content_sha256"]}]},
            ):
                record.write_text(json.dumps(receipt), encoding="utf-8")
                with patch.object(package.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, json.dumps(bad), "")):
                    with self.assertRaises(RuntimeError):
                        package.check_plugin_runtime(root, True, root)
                self.assertFalse(record.exists())
                with self.assertRaises(RuntimeError):
                    run_plugin_v2_ci.verify_runtime_receipt(bad)

    def test_check_plugin_runtime_strips_signing_env_secrets(self):
        receipt = self.current_receipt()
        poisoned_env = {key: f"secret-{key}" for key in package.SIGNING_ENV}
        poisoned_env["IRIS_NON_SIGNING_SENTINEL"] = "keep-me"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for windows in (False, True):
                with patch.dict(package.os.environ, poisoned_env, clear=False), \
                     patch.object(package.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, json.dumps(receipt), "")) as run:
                    package.check_plugin_runtime(root, windows, root)
                    passed_env = run.call_args.kwargs.get("env")
                    self.assertIsInstance(passed_env, dict)
                    for key in package.SIGNING_ENV:
                        self.assertNotIn(key, passed_env)
                    self.assertEqual(passed_env.get("IRIS_NON_SIGNING_SENTINEL"), "keep-me")

    def test_signed_entitlement_mismatch_is_rejected_before_distribution(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            frameworks = root / "Frameworks"
            frameworks.mkdir()
            rogue_plist = (
                '<?xml version="1.0"?><plist version="1.0"><dict>'
                '<key>com.apple.security.cs.allow-unsigned-executable-memory</key><true/>'
                '</dict></plist>'
            )
            with patch.object(package, "run", return_value=rogue_plist):
                with self.assertRaisesRegex(RuntimeError, "entitlements"):
                    package.sign_payload(root, root / "iris", frameworks, root, {}, "macos-arm64", "local", "0.0.1", False, root)


class MacContinuityTests(unittest.TestCase):
    def test_credentials_are_rejected_before_preparation_or_other_signing_modes(self):
        base = ["package.py", "--sdk", "sdk", "--output", "out", "--version", "0.0.1"]
        for platform, mode, phase in (
            ("darwin", "local", ["--prepare-only"]),
            ("darwin", "local", ["--resume", "--finalize-unsigned"]),
            ("darwin", "local", ["--package-only"]),
            ("darwin", "release", ["--resume", "--package-only"]),
            ("win32", "local", ["--resume", "--package-only"]),
            ("linux", "local", ["--resume", "--package-only"]),
        ):
            with (self.subTest(platform=platform, mode=mode, phase=phase),
                  patch.dict(os.environ, {"IRIS_MAC_CONTINUITY_PASSWORD": "fixture"}, clear=True),
                  patch.object(sys, "platform", platform),
                  patch.object(sys, "argv", [*base, "--mode", mode, *phase]),
                  patch.object(package.subprocess, "run") as run,
                  patch.object(package.macos_identity, "take_identity",
                               wraps=package.macos_identity.take_identity) as take):
                with self.assertRaises(RuntimeError):
                    package.main()
                take.assert_called_once_with(allowed=False)
                self.assertFalse(set(os.environ).intersection(package.macos_identity.ENV_NAMES))
                run.assert_not_called()

    def test_dmg_pin_is_checked_after_zip_comparison_and_failure_detaches(self):
        pin = "ab" * 32
        steps = []
        with (patch.dict(os.environ, {"IRIS_MAC_CONTINUITY_SHA256": pin.upper()}, clear=True),
              patch.object(verify_payload.subprocess, "run",
                           side_effect=lambda cmd, **kw: steps.append(cmd)) as run,
              patch.object(Path, "is_mount", return_value=True),
              patch.object(verify_payload, "verify_installed",
                           side_effect=lambda *a, **kw: steps.append(["zip", "compare"])),
              patch.object(verify_payload.macos_identity, "verify_identity",
                           side_effect=RuntimeError("wrong certificate")) as verify):
            with self.assertRaisesRegex(RuntimeError, "wrong certificate"):
                verify_payload.verify_dmg(Path("image.dmg"), Path("portable.zip"))
            self.assertEqual([cmd[1] for cmd in steps], ["verify", "attach", "compare", "detach"])
            verify.assert_called_once_with(steps[-1][-1] / "Iris.app", pin)
            run.reset_mock()
            for invalid in ({"IRIS_MAC_CONTINUITY_SHA256": "abc"}, {"IRIS_MAC_CONTINUITY_PASSWORD": "fixture"}):
                with patch.dict(os.environ, invalid), self.assertRaises(RuntimeError):
                    verify_payload.verify_dmg(Path("image.dmg"), Path("portable.zip"))
                run.assert_not_called()


class WindowsSigningTests(unittest.TestCase):
    def test_both_signers_share_the_selected_powershell_and_signtool_commands(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            system_root = root / "Windows $system"
            inbox = system_root / "System32/WindowsPowerShell/v1.0/powershell.exe"
            inbox.parent.mkdir(parents=True)
            inbox.touch()
            pwsh = root / "PowerShell $7/pwsh.exe"
            iscc = root / "Inno/ISCC.exe"
            payload = root / "Iris $payload"
            payload.mkdir()
            executable = payload / "Iris.exe"
            output = root / "Output"
            output.mkdir()
            script = root / "Release $q scripts/sign-windows.ps1"
            sdk_signtool = root / "Windows Kits/10/bin/10.0.22621.0/x64/signtool.exe"
            sdk_signtool.parent.mkdir(parents=True)
            sdk_signtool.write_bytes(b"MZ")

            for preferred, expected in ((pwsh, pwsh), (None, inbox)):
                with self.subTest(preferred=preferred), patch.dict(
                     package.os.environ,
                     {"SystemRoot": str(system_root), "WindowsSdkVerBinPath": str(sdk_signtool.parent.parent)},
                     clear=False,
                 ), \
                     patch.object(package, "__file__", str(script.with_name("package.py"))), \
                     patch.object(package.shutil, "which", side_effect={"pwsh.exe": preferred, "ISCC": str(iscc)}.get), \
                     patch.object(package, "run") as run:
                    package.sign_payload(payload, executable, payload, payload, {}, "windows-x86_64", "release",
                                         "0.0.1", True, output)
                    package.build_installer(payload, output, "iris", "0.0.1", True)
                    direct, installer, verify = (call.args[0] for call in run.call_args_list)
                    options = "-NoProfile -ExecutionPolicy Bypass -File"
                    self.assertEqual(
                        direct,
                        [expected.resolve(), *options.split(), script, "-SignTool", sdk_signtool.resolve(), "-File", executable],
                    )
                    self.assertIn("/DAppIcon=" + str(package.ROOT / "apps/desktop/app.ico"), installer)
                    signtool = next(arg for arg in installer if str(arg).startswith("/Siris="))
                    quoted = re.sub(r"\$(\$|q|f)", lambda m: {"$": "$", "q": '"', "f": f'"{executable}"'}[m[1]],
                                    signtool.removeprefix("/Siris="))
                    self.assertEqual(
                        quoted,
                        f'"{expected.resolve()}" {options} "{script}" -SignTool "{sdk_signtool.resolve()}" -File "{executable}"',
                    )
                    self.assertEqual(verify[:4], [sdk_signtool.resolve(), "verify", "/pa", "/all"])

    def test_windows_sign_payload_signs_both_iris_and_updater_helper(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            payload = root / "Iris"
            payload.mkdir()
            executable = payload / "iris.exe"
            updater = payload / "iris-updater.exe"
            media_dll = payload / "mpv-2.dll"
            for f in (executable, updater, media_dll):
                f.write_bytes(b"MZ")
            with patch.object(package, "_windows_signer", return_value=["signtool", "-File"]), \
                 patch.object(package, "run") as run:
                record = package.sign_payload(
                    payload, executable, payload, payload, {}, "windows-x86_64", "release",
                    "0.0.54", True, root,
                )
            self.assertEqual(record["signing"], "authenticode-verified")
            signed_files = [call.args[0][-1] for call in run.call_args_list]
            self.assertEqual(signed_files, [executable, updater, media_dll])

    def test_windows_signtool_resolves_trusted_sdk_and_override_and_ignores_cwd(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            pf86 = root / "Program Files (x86)"
            old_sdk = pf86 / "Windows Kits/10/bin/10.0.19041.0/x64/signtool.exe"
            new_sdk = pf86 / "Windows Kits/10/bin/10.0.22621.0/x64/signtool.exe"
            override_exe = root / "custom/signtool.exe"
            cwd_dir = root / "cwd"
            for exe in (old_sdk, new_sdk, override_exe, cwd_dir / "signtool.exe"):
                exe.parent.mkdir(parents=True, exist_ok=True)
                exe.write_bytes(b"MZ")
            for resolver in (package._windows_signtool, check_windows_installer.find_signtool):
                with self.subTest(resolver=resolver.__module__):
                    with patch.dict(os.environ, {"ProgramFiles(x86)": str(pf86), "PATH": ""}, clear=True):
                        self.assertEqual(resolver(), new_sdk.resolve())
                    with patch.dict(os.environ, {"IRIS_SIGNTOOL": str(override_exe), "PATH": ""}, clear=True):
                        self.assertEqual(resolver(), override_exe.resolve())
                    with patch.dict(os.environ, {"IRIS_SIGNTOOL": "relative/signtool.exe", "PATH": ""}, clear=True):
                        with self.assertRaisesRegex(RuntimeError, "IRIS_SIGNTOOL"):
                            resolver()
                    old_cwd = Path.cwd()
                    try:
                        os.chdir(cwd_dir)
                        with patch.dict(os.environ, {"PATH": f".{os.pathsep}relative"}, clear=True):
                            with self.assertRaisesRegex(RuntimeError, "signtool"):
                                resolver()
                    finally:
                        os.chdir(old_cwd)

    def test_windows_signer_ignores_relative_and_current_directory_pwsh(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            cwd_dir = root / "cwd"
            cwd_dir.mkdir()
            rogue = cwd_dir / "pwsh.exe"
            rogue.write_bytes(b"MZ")
            system_root = root / "Windows"
            inbox = system_root / "System32/WindowsPowerShell/v1.0/powershell.exe"
            inbox.parent.mkdir(parents=True)
            inbox.write_bytes(b"MZ")
            sdk_signtool = root / "Windows Kits/10/bin/10.0.22621.0/x64/signtool.exe"
            sdk_signtool.parent.mkdir(parents=True)
            sdk_signtool.write_bytes(b"MZ")
            old_cwd = Path.cwd()
            try:
                os.chdir(cwd_dir)
                with patch.dict(
                    package.os.environ,
                    {
                        "PATH": f".{os.pathsep}relative",
                        "SystemRoot": str(system_root),
                        "IRIS_SIGNTOOL": str(sdk_signtool),
                    },
                    clear=False,
                ):
                    signer = package._windows_signer()
                    self.assertEqual(signer[0], inbox.resolve())
                    self.assertEqual(signer[signer.index("-SignTool") + 1], sdk_signtool.resolve())
            finally:
                os.chdir(old_cwd)

    @unittest.skipUnless(os.name == "nt", "Windows PowerShell native quoting test")
    def test_sign_windows_ps1_preserves_quotes_and_rejects_relative_path_hijack(self):
        inbox = Path(os.environ.get("SystemRoot", r"C:\Windows")) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        if not inbox.is_file():
            self.skipTest("inbox powershell.exe unavailable")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            # Use a tiny compiled C# shim so Win32 CommandLineToArgvW parses the exact string without cmd.exe mangling.
            csc_candidates = sorted(Path(os.environ.get("SystemRoot", r"C:\Windows")).glob("Microsoft.NET/Framework64/*/csc.exe"))
            if not csc_candidates:
                self.skipTest("csc.exe unavailable")
            cs_src = root / "signtool.cs"
            cs_src.write_text(
                "using System; using System.IO; using System.Text;\n"
                "class P { static int Main(string[] a) {\n"
                "  File.AppendAllLines(Environment.GetEnvironmentVariable(\"OUT_LINES\"), a, Encoding.UTF8);\n"
                "  File.AppendAllText(Environment.GetEnvironmentVariable(\"OUT_LINES\"), \"---\\n\", Encoding.UTF8);\n"
                "  return 0;\n"
                "} }\n",
                encoding="utf-8",
                newline="\n",
            )
            fake_exe = root / "trusted bin/signtool.exe"
            fake_exe.parent.mkdir(parents=True)
            subprocess.run([str(csc_candidates[-1]), "/nologo", f"/out:{fake_exe}", str(cs_src)],
                           check=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            out_lines = root / "lines.txt"
            tricky_pw = 'pa"ss\\"word with $spaces\\'
            target_file = root / "Iris App.exe"
            target_file.write_bytes(b"MZ")
            base_env = os.environ.copy()
            base_env.pop("IRIS_SIGNTOOL", None)
            base_env.update(
                OUT_LINES=str(out_lines),
                IRIS_WINDOWS_PFX=str(root / "cert.pfx"),
                IRIS_WINDOWS_PFX_PASSWORD=tricky_pw,
                IRIS_TIMESTAMP_URL="http://timestamp.example.com",
            )
            # 1. Explicit -SignTool executes trusted binary and preserves tricky quoting.
            subprocess.run(
                [str(inbox), "-NoProfile", "-ExecutionPolicy", "Bypass", "-File",
                 str(RELEASE_DIR / "sign-windows.ps1"), "-SignTool", str(fake_exe), "-File", str(target_file)],
                env={**base_env, "PATH": ""},
                check=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            calls = [block.splitlines() for block in out_lines.read_text(encoding="utf-8-sig").split("---\n") if block]
            self.assertEqual(len(calls), 2)
            self.assertEqual(calls[0], [
                "sign", "/fd", "SHA256", "/td", "SHA256",
                "/tr", "http://timestamp.example.com",
                "/f", str(root / "cert.pfx"),
                "/p", tricky_pw,
                str(target_file),
            ])
            self.assertEqual(calls[1], ["verify", "/pa", "/all", str(target_file)])

            # 2. Rogue signtool.exe in CWD / relative PATH entry must NOT be executed when -SignTool is omitted.
            rogue_dir = root / "rogue"
            rogue_dir.mkdir()
            shutil.copy2(fake_exe, rogue_dir / "signtool.exe")
            out_lines.unlink()
            rejected = subprocess.run(
                [str(inbox), "-NoProfile", "-ExecutionPolicy", "Bypass", "-File",
                 str(RELEASE_DIR / "sign-windows.ps1"), "-File", str(target_file)],
                cwd=rogue_dir,
                env={**base_env, "PATH": f".{os.pathsep}..\\rogue"},
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
                errors="replace",
            )
            self.assertNotEqual(rejected.returncode, 0)
            self.assertFalse(out_lines.exists(), "Rogue relative-PATH signtool.exe must never be invoked")

    def test_installer_check_waits_for_cleanup_and_preserves_primary_error_when_uninstaller_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            installer = Path(directory) / "Iris-setup.exe"
            installer.write_bytes(b"MZ")
            waited = []

            def fake_run_setup(exe, *_args):
                dest = Path(exe) if exe.name == "unins000.exe" else Path(_args[0].removeprefix("/DIR=")) / "unins000.exe"
                if exe == installer:
                    dest.parent.mkdir(parents=True, exist_ok=True)
                    dest.write_bytes(b"MZ")
                    (dest.parent / "iris.exe").write_bytes(b"MZ")
                else:
                    raise subprocess.CalledProcessError(1, [str(exe)])

            def fake_sleep(seconds):
                waited.append(seconds)

            with patch.object(check_windows_installer, "residue", return_value=[]), \
                 patch.object(check_windows_installer, "value", return_value=None), \
                 patch.object(check_windows_installer, "key_exists", return_value=False), \
                 patch.object(check_windows_installer, "run_setup", side_effect=fake_run_setup), \
                 patch.object(check_windows_installer.time, "sleep", side_effect=fake_sleep):
                with self.assertRaisesRegex(RuntimeError, "Installation is incomplete"):
                    check_windows_installer.check(installer, signed=False, wait_timeout=0.05)
            self.assertTrue(waited, "Cleanup wait loop must still run before TemporaryDirectory teardown")

    def test_installer_check_requires_pdf_worker_and_verifies_its_signature(self):
        with tempfile.TemporaryDirectory() as directory:
            installer = Path(directory) / "Iris-setup.exe"
            installer.write_bytes(b"MZ")

            def make_run_setup(*, include_worker=True, include_worker_sha=True):
                def fake_run_setup(exe, *_args):
                    if exe == installer:
                        dest = Path(_args[0].removeprefix("/DIR="))
                        dest.mkdir(parents=True, exist_ok=True)
                        for rel in ("iris.exe", "iris-updater.exe", "unins000.exe",
                                    check_windows_installer.THUMBNAILS.CONTROL,
                                    check_windows_installer.THUMBNAILS.SERVER):
                            p = dest / rel
                            p.parent.mkdir(parents=True, exist_ok=True)
                            p.write_bytes(b"MZ")
                        if include_worker:
                            (dest / "iris-pdf-worker.exe").write_bytes(b"MZ")
                        if include_worker_sha:
                            (dest / "iris-pdf-worker.sha256").write_text("0" * 64 + "\n", encoding="utf-8")
                    else:
                        shutil.rmtree(Path(exe).parent, ignore_errors=True)
                return fake_run_setup

            # Counterexample A: standalone check without --portable must reject missing PDF worker or digest.
            for include_worker, include_worker_sha in ((False, True), (True, False)):
                with self.subTest(include_worker=include_worker, include_worker_sha=include_worker_sha):
                    with patch.object(check_windows_installer, "residue", return_value=[]), \
                         patch.object(check_windows_installer, "value", return_value=None), \
                         patch.object(check_windows_installer, "key_exists", return_value=True), \
                         patch.object(check_windows_installer, "run_setup", side_effect=make_run_setup(
                             include_worker=include_worker, include_worker_sha=include_worker_sha)):
                        with self.assertRaisesRegex(RuntimeError, "Installation is incomplete"):
                            check_windows_installer.check(installer, signed=False, wait_timeout=0.05)

            # Counterexample B & control: --signed must invoke verify_signed on iris-pdf-worker.exe.
            signed_paths = []

            class FakeWinreg:
                REG_SZ = 1

            thumb_state = {"enabled": False}
            dest_holder = {}

            def fake_run_setup_full(exe, *_args):
                if exe == installer:
                    dest_holder["dest"] = Path(_args[0].removeprefix("/DIR="))
                else:
                    thumb_state["enabled"] = False
                make_run_setup(include_worker=True, include_worker_sha=True)(exe, *_args)

            def fake_check_output(cmd, **_kwargs):
                action = cmd[1]
                if action == "enable":
                    thumb_state["enabled"] = True
                    return "on\n"
                return "on\n" if thumb_state["enabled"] else "off\n"

            def fake_value(key, name=""):
                if key in check_windows_installer.THUMB_KEYS:
                    return ("{thumb}", 1) if thumb_state["enabled"] else None
                if key == check_windows_installer.REGISTRATION and name == "Iris":
                    return (check_windows_installer.CAPABILITIES, 1)
                if key.endswith(r"\shell\open\command"):
                    return (f'"{dest_holder["dest"] / "iris.exe"}" "%1"', 1)
                if key == check_windows_installer.CAPABILITIES + r"\FileAssociations":
                    return (check_windows_installer.PROGID, 1)
                if name == check_windows_installer.PROGID:
                    return ("", 1)
                return None

            def record_signed(path):
                signed_paths.append(Path(path).name)

            with patch.object(check_windows_installer, "winreg", FakeWinreg), \
                 patch.object(check_windows_installer, "residue", return_value=[]), \
                 patch.object(check_windows_installer, "value", side_effect=fake_value), \
                 patch.object(check_windows_installer, "key_exists", return_value=True), \
                 patch.object(check_windows_installer, "run_setup", side_effect=fake_run_setup_full), \
                 patch.object(check_windows_installer.subprocess, "check_output", side_effect=fake_check_output), \
                 patch.object(check_windows_installer, "verify_signed", side_effect=record_signed):
                check_windows_installer.check(installer, signed=True, wait_timeout=0.05)

            self.assertIn("iris-pdf-worker.exe", signed_paths)
            self.assertIn("iris.exe", signed_paths)
            self.assertIn("iris-updater.exe", signed_paths)
            self.assertIn("unins000.exe", signed_paths)


class NotarizationAndArchiveTests(unittest.TestCase):
    def test_notarize_separates_stderr_warnings_and_saves_rejected_evidence(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            submission = root / "Iris.zip"
            submission.write_bytes(b"zip")
            app = root / "Iris.app"
            evidence = root / "notary-result.json"

            ok_submit = subprocess.CompletedProcess(
                args=[], returncode=0,
                stdout='{"id":"sub-1","status":"Accepted"}\n',
                stderr="Warning: keychain search list notice\n",
            )
            with patch.dict(package.os.environ, {"IRIS_NOTARY_PROFILE": "iris-prof"}, clear=False), \
                 patch.object(package, "_run_capture", return_value=ok_submit), \
                 patch.object(package, "run") as run_mock:
                package.notarize(submission, app, evidence)
                saved = json.loads(evidence.read_text(encoding="utf-8"))
                self.assertEqual(saved["status"], "Accepted")
                self.assertIn("keychain", saved["stderr"])
                self.assertEqual(len(run_mock.call_args_list), 2)

            bad_submit = subprocess.CompletedProcess(
                args=[], returncode=1,
                stdout='{"id":"sub-2","status":"Invalid"}\n',
                stderr="Submission rejected\n",
            )
            bad_log = subprocess.CompletedProcess(
                args=[], returncode=0,
                stdout='{"issues":[{"severity":"error","message":"Unsigned binary"}]}\n',
                stderr="",
            )
            evidence_bad = root / "notary-bad.json"
            with patch.dict(package.os.environ, {"IRIS_NOTARY_PROFILE": "iris-prof"}, clear=False), \
                 patch.object(package, "_run_capture", side_effect=[bad_submit, bad_log]), \
                 patch.object(package, "run") as run_mock:
                with self.assertRaisesRegex(RuntimeError, "did not accept"):
                    package.notarize(submission, app, evidence_bad)
                self.assertFalse(run_mock.called)
                saved_bad = json.loads(evidence_bad.read_text(encoding="utf-8"))
                self.assertEqual(saved_bad["status"], "Invalid")
                self.assertEqual(saved_bad["returncode"], 1)
                self.assertEqual(saved_bad["notary_log"]["issues"][0]["message"], "Unsigned binary")

    def test_verify_vendor_archive_requires_exact_file_set_match(self):
        with tempfile.TemporaryDirectory() as directory:
            archive_path = Path(directory) / "vendor.tar.gz"
            src = b"pub fn ok() {}\n"
            digest = hashlib.sha256(src).hexdigest()
            manifest = b'[package]\nname = "demo"\nversion = "0.1.0"\n'
            lock = ('[[package]]\nname = "demo"\nversion = "0.1.0"\n'
                    'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
                    f'checksum = "{"a" * 64}"\n').encode()
            checksum = json.dumps({"files": {"src/lib.rs": digest, "Cargo.toml": hashlib.sha256(manifest).hexdigest()},
                                   "package": "a" * 64}).encode()

            def write_archive(extra=None):
                with tarfile.open(archive_path, "w:gz") as tar:
                    for name, data in (("demo-0.1.0/src/lib.rs", src), ("demo-0.1.0/Cargo.toml", manifest),
                                       ("demo-0.1.0/.cargo-checksum.json", checksum)):
                        info = tarfile.TarInfo(name)
                        info.size = len(data)
                        tar.addfile(info, io.BytesIO(data))
                    if extra:
                        untracked = b"untracked"
                        info = tarfile.TarInfo(extra)
                        info.size = len(untracked)
                        tar.addfile(info, io.BytesIO(untracked))

            write_archive()
            package.verify_vendor_archive(archive_path, lock)
            for wrong in (lock.replace(b"a" * 64, b"b" * 64), lock.replace(b"demo", b"other"),
                          lock + lock.replace(b"demo", b"sqlite-wasm-rs")):
                with self.assertRaisesRegex(RuntimeError, "Cargo.lock"):
                    package.verify_vendor_archive(archive_path, wrong)
            for extra in ("demo-0.1.0/injected.rs", "demo-0.1.0/../override", "demo-0.1.0/src/lib.rs",
                          "demo-0.1.0/.cargo-checksum.json", "DEMO-0.1.0/src/lib.rs"):
                with self.subTest(extra=extra):
                    write_archive(extra)
                    with self.assertRaises(RuntimeError):
                        package.verify_vendor_archive(archive_path, lock)


class Avs3SourceTests(unittest.TestCase):
    def test_version_is_bound_to_source_and_resume_is_idempotent(self):
        original = "VER_R=remote\nVER_L=local\nVER_SHA1=checkout\n"
        revision = "a" * 40
        pinned = build_media.uavs3d_version_script(original, revision)
        self.assertEqual(pinned, f"VER_R=0\nVER_L=0\nVER_SHA1={revision}\n")
        self.assertEqual(build_media.uavs3d_version_script(pinned, revision), pinned)
        for changed in (original.replace("VER_L", "UNKNOWN"), original + "VER_R=1\n"):
            with self.assertRaisesRegex(RuntimeError, "version script"):
                build_media.uavs3d_version_script(changed, revision)


class MpvTrackSwitchTests(unittest.TestCase):
    def test_reloading_the_same_fixture_waits_for_its_own_load(self):
        m = verify_media
        events = iter((m.MPV_EVENT_END_FILE, m.MPV_EVENT_AUDIO_RECONFIG,
                       m.MPV_EVENT_START_FILE, m.MPV_EVENT_AUDIO_RECONFIG,
                       m.MPV_EVENT_FILE_LOADED, m.MPV_EVENT_COMMAND_REPLY))
        m.wait_for_file_loaded(lambda timeout: next(events))
        self.assertEqual(next(events), m.MPV_EVENT_COMMAND_REPLY)

    def test_failed_fixture_cannot_reuse_previous_audio_properties(self):
        m = verify_media
        for sequence in ((m.MPV_EVENT_FILE_LOADED, m.MPV_EVENT_NONE),
                         (m.MPV_EVENT_START_FILE, m.MPV_EVENT_END_FILE),
                         (m.MPV_EVENT_START_FILE, m.MPV_EVENT_NONE)):
            with self.subTest(sequence=sequence), self.assertRaises(RuntimeError):
                events = iter(sequence)
                m.wait_for_file_loaded(lambda timeout: next(events))

    def test_resume_checks_each_clock_against_cut_and_previous_sample(self):
        cut = 3.404
        fixture = Path("audio-switch.mka")
        for clock in ("audio-pts", "time-pos"):
            for offsets in ((-54,), (-15, -30), (200, 100)):
                with self.subTest(clock=clock, offsets=offsets), self.assertRaisesRegex(RuntimeError, clock):
                    values = iter(cut + us / 1e6 for us in offsets)
                    verify_media.check_resume_clocks(
                        lambda name: next(values) if name == clock else cut, cut, fixture)

    def test_resume_records_minima_without_comparing_asynchronous_clocks(self):
        cut = 3.465
        samples = {"audio-pts": iter((cut + 0.02, cut + 0.11)),
                   "time-pos": iter((cut - 0.00001, cut + 0.1))}
        result = verify_media.check_resume_clocks(lambda name: next(samples[name]), cut, Path("audio-switch.mka"))
        self.assertEqual(result, {"cut": cut, "minimum": {"audio-pts": cut + 0.02, "time-pos": cut - 0.00001}})

    def test_track_state_reset_is_unambiguous_and_idempotent(self):
        with tempfile.TemporaryDirectory() as tmp:
            mpv = Path(tmp)
            seek = mpv / "demux/demux.c"
            reset = mpv / "audio/out/buffer.c"
            clip = mpv / "audio/aframe.c"
            player = mpv / "player/audio.c"
            player.parent.mkdir()
            header = mpv / "player/core.h"
            header.write_text("""    bool underrun;      // for cache pause logic
};
int reinit_audio_filters(struct MPContext *mpctx);
double playing_audio_pts(struct MPContext *mpctx);""")
            playloop = mpv / "player/playloop.c"
            playloop.write_text("""        if (mpctx->ao) {
            bool eof = mpctx->audio_status == STATUS_EOF;
            ao_set_paused(mpctx->ao, internal_paused, eof);
        }""")
            resample = mpv / "filters/f_swresample.c"
            resample.parent.mkdir()
            resample.write_text("""    double current_pts;
        p->current_pts = mp_aframe_end_pts(in);
        mp_aframe_skip_samples(in, consume_in);
    }

    if (out_samples) {
        if (p->current_pts != MP_NOPTS_VALUE) {
            double delay = get_delay(p) * mp_aframe_get_speed(out) +
                           mp_aframe_duration(out) +
                           (p->input ? mp_aframe_duration(p->input) : 0);
            mp_aframe_set_pts(out, p->current_pts - delay);
            mp_aframe_mul_speed(out, p->speed);
            !p->avrctx)""")
            player.write_text("""    bool eof = mpctx->audio_status == STATUS_EOF;
    ao_set_paused(mpctx->ao, get_internal_paused(mpctx), eof);
// Return pts value corresponding to the start point of audio written to the
// ao queue so far.
"""
                              "    ao_c->last_out_pts = MP_NOPTS_VALUE;\n    ao_c->out_eof = false;\n"
                              "    return pts - mpctx->audio_speed * ao_get_delay(mpctx->ao);\n"
                              "        double real_samplerate = mp_aframe_get_rate(af) / mpctx->audio_speed;\n"
                              "        ao_chain_set_ao(ao_c, mpctx->ao);\n        talloc_free(out_fmt);\n"
                              "        ao_c->last_out_pts = mp_aframe_end_pts(af);\n        update_throttle(mpctx);")
            seek.parent.mkdir()
            reset.parent.mkdir(parents=True)
            clip.write_text("int skip = (start - f->pts) * rate;\nint new = (end - f->pts) * rate;")
            original = "    in->seeking = true;\n    in->seek_flags = SEEK_HR;\n    in->seek_pts = start_ts;"
            seek.write_text(original)
            reset.write_text("""    if (pos > 0)
        p->end_time_ns = out_time_ns;

    if (pos < samples && p->playing && !p->paused) {
    p->hw_paused = false;
    p->end_time_ns = 0;
    int64_t end_time_ns;        // absolute output time of last played sample
    int64_t queued_time_ns;     // duration of samples that have been queued to
                                // the device but have not been played.
                                // This field is only set in ao_set_paused(),
                                // and is considered as a temporary solution;
                                // DO NOT USE IT IN OTHER PLACES.
        int64_t now = mp_time_ns();
                is_hw_paused = p->hw_paused = !!ao->driver->set_pause;
            }
            is_hw_paused = p->hw_paused;
            p->hw_paused = false;
        if (is_hw_paused) {
            if (paused) {
                ao->driver->set_pause(ao, true);
                p->queued_time_ns = p->end_time_ns - mp_time_ns();
            } else {
                p->end_time_ns = p->queued_time_ns + mp_time_ns();
                ao->driver->set_pause(ao, false);
            }
        } else {""")
            for _ in range(2):
                build_media.prepare_mpv_track_switch(mpv)
                self.assertEqual(seek.read_text().count("in->eof = false;"), 1)
                self.assertEqual(reset.read_text().count("p->prepause_state = (struct mp_pcm_state){0};"), 1)
                self.assertIn("if (pos > 0)\n            p->trailing_silence = 0;", reset.read_text())
                self.assertEqual(reset.read_text().count("p->trailing_silence += samples - pos;"), 1)
                self.assertIn("p->end_time_ns = out_time_ns - MP_TIME_S_TO_NS(padding);", reset.read_text())
                self.assertIn("!p->paused && p->end_time_ns <= mp_time_ns()", reset.read_text())
                self.assertNotIn("queued_time_ns", reset.read_text())
                self.assertIn("p->hw_paused ? 0 : mp_time_ns()", reset.read_text())
                self.assertIn("is_hw_paused ? p->end_time_ns - mp_time_ns() : 0", reset.read_text())
                self.assertIn("p->end_time_ns += mp_time_ns();", reset.read_text())
                self.assertIn("int skip = lrint((start - f->pts) * rate);", clip.read_text())
                self.assertIn("int new = lrint((end - f->pts) * rate);", clip.read_text())
                self.assertEqual(player.read_text().count("MPV_EVENT_AUDIO_RECONFIG"), 1)
                self.assertEqual(player.read_text().count("prev + samples / real_samplerate"), 1)
                self.assertLess(player.read_text().index("speed = (ao_c->last_out_pts - prev) / seconds;"),
                                player.read_text().index("ao_c->speeds[0].seconds += seconds;"))
                self.assertEqual(header.read_text().count("struct ao_speed_span"), 1)
                self.assertEqual(player.read_text().count("ao_c->num_speeds = 0;"), 1)
                self.assertNotIn("mpctx->audio_speed", player.read_text())
                self.assertIn("audio_update_pause(mpctx);", playloop.read_text())
                self.assertIn("trim_audio_spans(mpctx->ao_chain);", player.read_text())
                self.assertIn("double part = MPMIN(delay, c->speeds[i].seconds);", player.read_text())
                swr = resample.read_text()
                self.assertEqual(swr.count("mp_aframe_mul_speed"), 1)
                self.assertLess(swr.index("mp_aframe_mul_speed"), swr.index("mp_aframe_set_pts"))
                self.assertIn("mp_aframe_set_speed(p->out_fmt, mp_aframe_get_speed(out))", swr)
                self.assertIn("p->in_speed != mp_aframe_get_speed(input) && get_delay(p) > 0", swr)
                self.assertLess(swr.index("mp_aframe_skip_samples"), swr.index("p->current_pts ="))
                self.assertNotIn("mp_aframe_duration(p->input)", swr)
            resample.write_text("changed")
            with self.assertRaisesRegex(RuntimeError, "f_swresample.c"):
                build_media.prepare_mpv_track_switch(mpv)
            resample.write_text(swr)
            player.write_text("changed")
            with self.assertRaisesRegex(RuntimeError, "audio.c"):
                build_media.prepare_mpv_track_switch(mpv)
            clip.write_text("changed")
            with self.assertRaisesRegex(RuntimeError, "aframe.c"):
                build_media.prepare_mpv_track_switch(mpv)
            reset.write_text("changed")
            with self.assertRaisesRegex(RuntimeError, "buffer.c"):
                build_media.prepare_mpv_track_switch(mpv)
            seek.write_text(original + "\n" + original)
            with self.assertRaisesRegex(RuntimeError, "demux.c"):
                build_media.prepare_mpv_track_switch(mpv)


class WindowsWasapiSourceTests(unittest.TestCase):
    def test_shared_priming_keeps_media_until_render_event_and_accounts_for_clock(self):
        source = """    INT64 diff = sample_count - sample_position;
    *delay_ns = diff * 1e9 / state->format.Format.nSamplesPerSec;
    if (sample_count > 0 && *delay_ns <= 0) {
        MP_WARN(state, "Under-run");
    }
    thread_reset(ao);
    thread_feed(ao);
    thread_unpause(ao);"""
        result = build_media.windows_wasapi_source(source)
        self.assertEqual(build_media.windows_wasapi_source(result), result)
        clock, start = result.split("thread_reset(ao);")
        self.assertIn("if (state->share_mode == AUDCLNT_SHAREMODE_SHARED)\n"
                      "        diff += state->bufferFrameCount;", clock)
        self.assertIn("if (sample_count > 0 && *delay_ns <= 0)", clock)
        shared, exclusive = start.split("} else {")
        self.assertIn("if (state->share_mode == AUDCLNT_SHAREMODE_SHARED)", shared)
        self.assertIn("AUDCLNT_BUFFERFLAGS_SILENT", shared)
        self.assertNotIn("thread_feed", shared)
        self.assertIn("thread_feed(ao);", exclusive)
        self.assertEqual(start.count("thread_unpause(ao);"), 1)
        for changed in (source * 2, source.replace("thread_feed(ao);", ""),
                        source.replace("sample_count - sample_position", "0")):
            with self.assertRaisesRegex(RuntimeError, "WASAPI"):
                build_media.windows_wasapi_source(changed)


class MacLibmpvSourceTests(unittest.TestCase):
    meson = """if posix and not features['cocoa']
    sources += files('osdep/language-posix.c')
endif
videotoolbox_gl = get_option('videotoolbox-gl').require(
    features['gl-cocoa'] or features['ios-gl'],
    error_message: 'gl-cocoa nor ios-gl could be found!',
)"""
    stream = "#if HAVE_COCOA\n        if (fcntl(p->fd, F_RDAHEAD, 0) < 0) {"

    def test_embedded_mpv_preserves_native_language_and_network_reads_on_resume(self):
        meson, stream = build_media.macos_libmpv_sources(self.meson, self.stream)
        self.assertIn("sources += files('osdep/language-mac.c')", meson)
        self.assertNotIn("language-posix.c", meson)
        self.assertIn("darwin and plain_gl.allowed() and not features['cocoa']", meson)
        self.assertEqual(stream, "#if HAVE_DARWIN && defined(F_RDAHEAD)\n        if (fcntl(p->fd, F_RDAHEAD, 0) < 0) {")
        self.assertEqual(build_media.macos_libmpv_sources(meson, stream), (meson, stream))

    def test_embedded_mpv_rejects_changed_or_ambiguous_upstream_sources(self):
        with self.assertRaisesRegex(RuntimeError, "language"):
            build_media.macos_libmpv_sources(self.meson.replace("language-posix", "unknown"), self.stream)
        with self.assertRaisesRegex(RuntimeError, "read-ahead"):
            build_media.macos_libmpv_sources(self.meson, self.stream * 2)


class MacDependencyTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        root = Path(folder.name).resolve()
        self.prefix = root / "relocated SDK/prefix"
        self.frameworks = root / "Frameworks"
        self.frameworks.mkdir()
        self.executable = root / "iris"
        self.files = {}
        self.ids = {}
        self.dependencies = {}
        self.commands = []

    def dylib(self, relative, identity, pinned=True):
        path = self.prefix / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(relative, encoding="utf-8", newline="\n")
        if pinned:
            self.files[relative] = package.sha(path)
            self.ids[path.name] = identity
            self.dependencies[path.name] = [identity]
        return path

    def run_tool(self, args):
        self.commands.append(args)
        binary = args[-1]
        if args[0] == "codesign":
            return ""
        if args[0] == "lipo":
            return "arm64\n"
        if args[0] == "otool":
            header = f"{binary}:\n"
            if "-D" in args:
                return f"{header}{self.ids[binary.name]}\n"
            if "-L" in args:
                return header + "".join(f"\t{dep} (compatibility version 1.0.0, current version 1.0.0)\n"
                                        for dep in self.dependencies[binary.name])
            return header + "cmd LC_RPATH\ncmdsize 32\npath /old build/prefix/lib (offset 12)\n"
        if args[0] == "strip":
            self.assertEqual(args, ["strip", "-S", self.executable])
            return ""
        self.assertEqual(args[0], "install_name_tool")
        return ""

    def resolve(self, imports):
        self.dependencies[self.executable.name] = imports
        with patch.object(package, "run", self.run_tool):
            return package.mac_dependencies(self.executable, self.prefix, {"files": self.files}, self.frameworks, "arm64")

    def test_relocated_absolute_install_id_and_nested_sdk_paths(self):
        mpv_id = "/old build/prefix/lib/libmpv.2.dylib"
        dep = "/old build/prefix/lib/private/libhelper.dylib"
        system = "/usr/lib/libSystem.B.dylib"
        self.dylib("lib/libmpv.2.dylib", mpv_id)
        self.dylib("lib/private/libhelper.dylib", "@rpath/private/libhelper.dylib")
        self.dependencies["libmpv.2.dylib"].append(dep)
        graph = self.resolve([mpv_id, system])
        self.assertEqual([cmd for cmd in self.commands if cmd[0] == "strip"],
                         [["strip", "-S", self.executable]])
        self.assertEqual(graph[self.executable.name], [mpv_id, system])
        self.assertEqual({path.name for path in self.frameworks.iterdir()}, {"libmpv.2.dylib", "libhelper.dylib"})
        self.assertIn(["install_name_tool", "-change", mpv_id, "@rpath/libmpv.2.dylib", self.executable], self.commands)
        self.assertIn(["install_name_tool", "-change", dep, "@rpath/libhelper.dylib",
                       self.frameworks / "libmpv.2.dylib"], self.commands)
        self.assertTrue(any(command[1] == "-delete_rpath" for command in self.commands))
        self.assertFalse(any(command[1:3] == ["-change", system] for command in self.commands))

    def test_rejects_sdk_swift_imports_even_when_system_runtime_exists_on_builder(self):
        mpv = "@rpath/libmpv.2.dylib"
        self.dylib("lib/libmpv.2.dylib", mpv)
        swift = "/usr/lib/swift/libswiftCore.dylib"
        self.resolve([mpv, swift])  # The rule is scoped to the media SDK.
        self.dependencies["libmpv.2.dylib"].append(swift)
        with self.assertRaisesRegex(RuntimeError, "Swift runtime dependency.*libmpv"):
            self.resolve([mpv])

    def test_resolves_a_pinned_symlink_alias_after_relocation(self):
        identity = "/old build/prefix/lib/libmedia.2.dylib"
        source = self.dylib("lib/libmedia.2.dylib", identity)
        alias = source.with_name("libmedia.dylib")
        try:
            alias.symlink_to(source.name)
        except OSError as error:
            self.skipTest(f"Cannot create a test symlink: {error}")
        self.files["lib/libmedia.dylib"] = package.sha(alias)
        self.dependencies[alias.name] = [identity]
        self.resolve(["/old build/prefix/lib/libmedia.dylib"])
        staged = self.frameworks / alias.name
        self.assertEqual(staged.read_bytes(), source.read_bytes())
        self.assertFalse(staged.is_symlink())

    def test_absolute_install_id_can_differ_from_sdk_layout(self):
        old_id = "/original staging/lib/libmedia.dylib"
        self.dylib("lib/private/libmedia.dylib", old_id)
        self.resolve([old_id])
        self.assertTrue((self.frameworks / "libmedia.dylib").is_file())

    def test_rejects_external_and_unpinned_imports(self):
        verified = "/old build/prefix/lib/libverified.dylib"
        self.dylib("lib/libverified.dylib", verified)
        self.dylib("lib/libunpinned.dylib", "", pinned=False)
        for dep, message in (
            ("/opt/homebrew/lib/libverified.dylib", "Homebrew/MacPorts"),
            ("/external/lib/libverified.dylib", "External dylib"),
            ("/old build/prefix/lib/libunpinned.dylib", "External dylib"),
        ):
            with self.subTest(dep=dep), self.assertRaisesRegex(RuntimeError, message):
                self.resolve([dep])

    def test_does_not_read_install_ids_from_dylibs_with_wrong_hash(self):
        dep = "@rpath/libchanged.dylib"
        self.dylib("lib/libchanged.dylib", dep).write_bytes(b"changed")
        with self.assertRaisesRegex(RuntimeError, "Unverified media dylib"):
            self.resolve([dep])
        self.assertFalse(self.commands)

    def test_verify_media_stages_relocated_mac_sdk_with_loader_rpath(self):
        used_symlinks = True
        for name in ("mpv", "avcodec", "avfilter", "avformat", "avutil", "swresample", "swscale"):
            real_rel = f"lib/lib{name}.1.dylib"
            real_id = f"/old build/prefix/{real_rel}"
            real = self.dylib(real_rel, real_id)
            alias = real.with_name(f"lib{name}.dylib")
            try:
                alias.symlink_to(real.name)
                self.files[f"lib/lib{name}.dylib"] = package.sha(alias)
            except OSError:
                used_symlinks = False
                self.dylib(f"lib/lib{name}.dylib", f"/old build/prefix/lib/lib{name}.dylib")
        self.dependencies["libmpv.1.dylib" if used_symlinks else "libmpv.dylib"].append(
            "/old build/prefix/lib/libavcodec.1.dylib"
        )

        def loader_mock(name, path):
            spec = spec_from_file_location(name, path)
            mod = module_from_spec(spec)
            spec.loader.exec_module(mod)
            mod.run = self.run_tool
            return mod

        with tempfile.TemporaryDirectory() as stage_tmp:
            stage_dir = Path(stage_tmp).resolve()
            with patch.object(verify_media, "module_from_spec", side_effect=lambda _: loader_mock("iris_package", RELEASE_DIR / "package.py")):
                class _Spec:
                    class loader:
                        @staticmethod
                        def exec_module(_mod):
                            pass
                with patch.object(verify_media, "spec_from_file_location", return_value=_Spec):
                    verify_media.stage_relocated_mac_sdk(
                        self.prefix,
                        {"target": "macos-arm64", "files": self.files},
                        stage_dir,
                    )
            self.assertFalse(any(cmd[0] == "strip" for cmd in self.commands))
            expected_mpv = "libmpv.1.dylib" if used_symlinks else "libmpv.dylib"
            if used_symlinks:
                self.assertTrue((stage_dir / "libmpv.dylib").is_symlink())
            self.assertTrue((stage_dir / expected_mpv).is_file())
            self.assertTrue((stage_dir / "libavcodec.1.dylib").is_file())
            self.assertIn(
                ["install_name_tool", "-add_rpath", "@loader_path", stage_dir / expected_mpv],
                self.commands,
            )


class PackagingSecurityAndComplianceTests(unittest.TestCase):
    def test_dynamic_msvc_runtime_is_only_expected_on_the_debug_executable(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            exe, prefix, stage = root / "iris.exe", root / "sdk", root / "stage"
            prefix.mkdir()
            stage.mkdir()
            media = prefix / "mpv.dll"
            media.write_bytes(b"verified")
            args = exe, prefix, {"files": {"mpv.dll": package.sha(media)}}, stage
            with patch.object(package, "imports_pe", return_value=["VCRUNTIME140.dll"]):
                with self.assertRaisesRegex(RuntimeError, "Unapproved external DLL VCRUNTIME140"):
                    package.windows_dependencies(*args)
                self.assertEqual(
                    package.windows_dependencies(*args, debug_executable=True),
                    {"iris.exe": ["VCRUNTIME140.dll"]},
                )
            with patch.object(package, "imports_pe", side_effect=[["mpv.dll"], ["VCRUNTIME140.dll"]]):
                with self.assertRaisesRegex(RuntimeError, "Unapproved external DLL VCRUNTIME140"):
                    package.windows_dependencies(*args, debug_executable=True)
            with patch.object(package, "imports_pe", return_value=["other.dll"]):
                with self.assertRaisesRegex(RuntimeError, "Unapproved external DLL other"):
                    package.windows_dependencies(*args, debug_executable=True)

    def test_windows_stage_payload_and_standalone_updater_import_isolation(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            built = root / "unsigned/iris.exe"
            updater_src = root / "unsigned/iris-updater.exe"
            worker_src = root / "unsigned/iris-pdf-worker.exe"
            built.parent.mkdir()
            built.write_bytes(b"MZ-app")
            updater_src.write_bytes(b"MZ-updater")
            worker_src.write_bytes(b"MZ-pdf-worker")

            with self.assertRaisesRegex(RuntimeError, "PDF worker binary missing"):
                package.stage_payload(root / "bad-worker", built, True, "0.0.54", updater=updater_src)
            with self.assertRaisesRegex(RuntimeError, "Windows swap helper binary missing"):
                package.stage_payload(root / "bad-payload", built, True, "0.0.54", pdf_worker=worker_src)

            payload = root / "Iris"
            exe, frameworks = package.stage_payload(
                payload, built, True, "0.0.54", updater=updater_src, pdf_worker=worker_src
            )
            self.assertEqual(exe, payload / "iris.exe")
            self.assertEqual(frameworks, payload)
            self.assertEqual((payload / "iris-updater.exe").read_bytes(), b"MZ-updater")
            self.assertEqual((payload / "iris-pdf-worker.exe").read_bytes(), b"MZ-pdf-worker")
            self.assertEqual(
                (payload / "iris-pdf-worker.sha256").read_text(encoding="utf-8").strip(),
                package.sha(payload / "iris-pdf-worker.exe"),
            )

            prefix = root / "sdk"
            prefix.mkdir()
            media = prefix / "mpv.dll"
            media.write_bytes(b"verified")
            manifest = {"files": {"mpv.dll": package.sha(media)}}
            updater = payload / "iris-updater.exe"

            with patch.object(package, "imports_pe", side_effect=[["KERNEL32.dll"], ["KERNEL32.dll", "shell32.dll"]]):
                graph = package.windows_dependencies(
                    exe, prefix, manifest, payload, standalone_executables=(updater,)
                )
            self.assertEqual(graph, {"iris.exe": ["KERNEL32.dll"], "iris-updater.exe": ["KERNEL32.dll", "shell32.dll"]})

            with patch.object(package, "imports_pe", side_effect=[["KERNEL32.dll"], ["mpv.dll"]]):
                with self.assertRaisesRegex(RuntimeError, "must not import media SDK DLL mpv.dll"):
                    package.windows_dependencies(
                        exe, prefix, manifest, payload, standalone_executables=(updater,)
                    )

            with patch.object(package, "imports_pe", side_effect=[["KERNEL32.dll"], ["VCRUNTIME140.dll"]]):
                with self.assertRaisesRegex(RuntimeError, "Unapproved external DLL VCRUNTIME140.dll"):
                    package.windows_dependencies(
                        exe, prefix, manifest, payload, standalone_executables=(updater,)
                    )
            with patch.object(package, "imports_pe", side_effect=[["KERNEL32.dll"], ["VCRUNTIME140.dll"]]):
                graph = package.windows_dependencies(
                    exe, prefix, manifest, payload, debug_executable=True, standalone_executables=(updater,)
                )
                self.assertEqual(graph["iris-updater.exe"], ["VCRUNTIME140.dll"])

    def test_windows_display_profile_and_accessibility_use_system_imports(self):
        for dll in ("Mscms.DLL", "UIAutomationCore.DLL", "ComBase.DLL"):
            with self.subTest(dll=dll), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                exe, prefix, stage = root / "iris.exe", root / "sdk", root / "stage"
                prefix.mkdir()
                stage.mkdir()
                manifest = {"files": {}}
                with patch.object(package, "imports_pe", return_value=[dll]):
                    graph = package.windows_dependencies(exe, prefix, manifest, stage)
                    self.assertEqual(graph, {"iris.exe": [dll]})
                    self.assertEqual(list(stage.iterdir()), [])
                    # An unverified SDK copy must not fall through to the OS list.
                    (prefix / dll.lower()).write_bytes(b"not a verified SDK file")
                    with self.assertRaisesRegex(RuntimeError, "Unverified media DLL"):
                        package.windows_dependencies(exe, prefix, manifest, stage)
                for name in (f"{Path(dll).stem}-extra.dll", f"subdir\\{dll}"):
                    with self.subTest(name=name), patch.object(package, "imports_pe", return_value=[name]):
                        with self.assertRaisesRegex(RuntimeError, "Unapproved external DLL"):
                            package.windows_dependencies(exe, prefix, manifest, stage)
                self.assertEqual(list(stage.iterdir()), [])

    def test_application_inputs_excludes_deleted_icon_concepts(self):
        self.assertFalse((package.ROOT / "Resources/IconConcepts").exists())
        inputs = package.application_inputs()
        self.assertFalse(any("IconConcepts" in path for path in inputs))

    def test_workspace_member_cannot_redirect_source_collection_into_output(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root / "Cargo.toml").write_text('[workspace]\nmembers = ["apps/desktop"]\n')
            (root / "apps").mkdir()
            (root / "out").mkdir()
            (root / "out/Cargo.toml").touch()
            (root / "out/private.mkv").touch()
            try:
                (root / "apps/desktop").symlink_to(root / "out", target_is_directory=True)
            except OSError as error:
                if getattr(error, "winerror", None) == 1314:
                    self.skipTest("Windows requires permission to create directory symlinks")
                raise
            with patch.object(package, "ROOT", root), self.assertRaisesRegex(RuntimeError, "apps/desktop"):
                package.application_inputs()

    def test_application_source_passes_offline_cargo_metadata_and_excludes_build_artifacts(self):
        with tempfile.TemporaryDirectory() as directory:
            dest = Path(directory)
            package.application_source(dest)
            source_root = dest / "iris-source"
            self.assertTrue((source_root / "scripts/build-official-plugins.py").is_file())
            self.assertTrue((source_root / "examples/plugins/watch-stats/Cargo.toml").is_file())
            self.assertTrue((source_root / "examples/plugins/virtual-audio/Cargo.toml").is_file())
            for module in ("support", "mock", "playback"):
                self.assertTrue((source_root / f"examples/plugins/shared/{module}.rs").is_file())
            with (source_root / "Cargo.toml").open("rb") as manifest:
                patches = tomllib.load(manifest)["patch"]["crates-io"]
            renderer = Path(patches["gpui_renderer_d3d11"]["path"])
            for name in ("Cargo.toml", "build.rs", "LICENSE-APACHE", "NOTICE", "src/directx_renderer.rs", "src/shaders.hlsl"):
                self.assertEqual((source_root / renderer / name).read_bytes(),
                                 (package.ROOT / renderer / name).read_bytes())
            self.assertFalse((source_root / "docs").exists())
            for path in ("CHANGELOG.md", "examples/registry.json", "scripts/iris-plugin.py", "scripts/check-windows-installer.py",
                         "scripts/release/rebuild.py", "scripts/release/REBUILD.md", "tools/cli/templates/deno.lock",
                         "scripts/test_next_install.py", "scripts/release/next_install.py",
                         "crates/iris-plugin-host/Cargo.toml", "crates/iris-data/Cargo.toml",
                         "examples/plugins/playback-desk/plugin.json", "examples/plugins/slate-minimal/plugin.json",
                         "examples/plugins/deep-cinema/plugin.json", "examples/plugins/deep-cinema/assets/cinema.json",
                         "examples/plugins/playback-desk/assets/desk.json", "examples/plugins/playback-desk/assets/notes.json",
                         *(f"examples/plugins/{project}/assets/{file}"
                           for project in ("deep-cinema", "playback-desk")
                           for file in ("play.svg", "locales/en.json", "locales/zh-Hans.json")),
                         "examples/plugins/reading-layout/plugin.json", "examples/plugins/reading-layout/assets/main.json",
                         "tests/probes/plugin_ui/plugin.json", "tests/probes/plugin_ui/command.js", "tests/probes/plugin_ui/panel.jsx",
                         "tests/probes/media/timeline.mkv", "tests/probes/media/generate.py",
                         "tests/probes/photo_tiles/panorama.rs",
                         "tests/probes/sync_group/camera-a.mkv", "tests/probes/sync_group/camera-b.mkv",
                         "tests/probes/sync_group/arm.c3d", "tests/probes/sync_group/generate.py",
                         "tests/probes/feed/player.rs", "tests/probes/webdav_viewer/source.rs", "tests/fixtures/sdk/replay.rs", "tests/fixtures/sdk/0.0.9/bindings.d.ts",
                         "tests/fixtures/sdk/0.0.10/viewer_read.json", "tests/fixtures/sdk/0.0.10/viewer_display.json",
                         "tests/fixtures/sdk/0.0.10/viewer_input.json", "tests/fixtures/sdk/0.0.10/bindings.d.ts",
                         "crates/iris-plugin-sdk/examples/viewer/Cargo.lock",
                         "tests/fixtures/preview/alpha.jxl",
                         "tests/fixtures/preview/plain.jxl", "tests/fixtures/preview/right.dng"):
                with self.subTest(path=path):
                    self.assertTrue((source_root / path).is_file())
                    self.assertEqual((source_root / path).read_bytes(), (package.ROOT / path).read_bytes())
            # Host discovery reads the manifest alone for these examples.
            for project in ("cinema-ui", "daylight-studio", "nordic-glass", "pot-studio", "slate-minimal"):
                folder = Path("examples/plugins") / project
                self.assertEqual([p.name for p in (source_root / folder).iterdir()], ["plugin.json"])
                self.assertEqual((source_root / folder / "plugin.json").read_bytes(),
                                 (package.ROOT / folder / "plugin.json").read_bytes())
            # Load the recovery tools and their frozen inputs without the original checkout on PYTHONPATH.
            for script in ("plugin_rollback", "community_plugins", "verify_upgrade", "rebuild", "verify_payload"):
                with self.subTest(script=script):
                    subprocess.run([sys.executable, "-E", "-B", f"scripts/release/{script}.py", "--help"],
                                   cwd=source_root, check=True, stdout=subprocess.DEVNULL)
            subprocess.run([sys.executable, "-E", "-B", "-S", "-c", "from legacy_snapshot import inputs\ninputs()"],
                           cwd=source_root / "scripts", check=True)

            metadata = json.loads(
                subprocess.run(
                    ["cargo", "metadata", "--offline", "--locked", "--no-deps", "--format-version", "1"],
                    cwd=source_root,
                    check=True,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                ).stdout
            )
            names = {pkg["name"] for pkg in metadata["packages"]}
            self.assertTrue({"iris", "iris-cli", "iris-data", "iris-plugin-host", "iris-example-watch-stats",
                             "iris-example-virtual-audio"} <= names)

        reuse_inputs = package._rust_reuse_inputs(package.application_inputs())
        self.assertIn("examples/plugins/watch-stats/Cargo.toml", reuse_inputs)
        self.assertIn("examples/plugins/virtual-audio/Cargo.toml", reuse_inputs)
        self.assertIn("third_party/gpui_renderer_d3d11/LICENSE-APACHE", reuse_inputs)
        self.assertIn("third_party/gpui_renderer_d3d11/NOTICE", reuse_inputs)
        self.assertIn("third_party/gpui_renderer_d3d11/src/directx_renderer.rs", reuse_inputs)

        # Verify workspace member build artifacts and excluded paths are omitted.
        with tempfile.TemporaryDirectory() as directory:
            fake_root = Path(directory).resolve()
            (fake_root / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/demo", "examples/plugins/ws-member"]\n',
                encoding="utf-8",
                newline="\n",
            )
            (fake_root / "scripts").mkdir()
            (fake_root / "scripts/build-official-plugins.py").write_text("# official\n", encoding="utf-8")
            for rel in (
                "crates/demo/Cargo.toml",
                "crates/demo/src/lib.rs",
                "crates/demo/.DS_Store",
                "crates/demo/target/debug/build.out",
                "Resources/IconConcepts/draft.svg",
                "Resources/Icons/ok.svg",
                "scripts/release/package.py",
                "scripts/fixtures/unrelated.json",
                "scripts/release/__pycache__/package.pyc",
                "scripts/release/stale.pyc",
                "examples/plugins/ws-member/Cargo.toml",
                "examples/plugins/ws-member/src/lib.rs",
                "examples/plugins/ws-member/target/release/ws_member.wasm",
                "examples/plugins/ws-member/__pycache__/tmp.pyc",
                "examples/plugins/ws-member/.DS_Store",
                "examples/plugins/non-member/plugin.json",
                "out/local.mkv",
                "tests/probes/media/unrelated.mkv",
                "tests/probes/media/out/local.mkv",
                "tests/fixtures/preview/unrelated.jpg",
                "third_party/local/target/debug/build.out",
                "third_party/local/.git/config",
            ):
                p = fake_root / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text("x\n", encoding="utf-8")

            with patch.object(package, "ROOT", fake_root):
                fake_inputs = package.application_inputs()
            self.assertEqual(
                set(fake_inputs.keys()),
                {
                    "Cargo.toml",
                    "scripts/build-official-plugins.py",
                    "crates/demo/Cargo.toml",
                    "crates/demo/src/lib.rs",
                    "Resources/Icons/ok.svg",
                    "scripts/release/package.py",
                    "examples/plugins/ws-member/Cargo.toml",
                    "examples/plugins/ws-member/src/lib.rs",
                },
            )

    def test_local_dependency_licenses_ship_without_a_registry_vendor_entry(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            for name in ("Cargo.lock", "LICENSE-MIT"):
                (root / name).touch()
            local = root / "third_party/renderer"
            local.mkdir(parents=True)
            (local / "Cargo.toml").touch()
            (local / "NOTICE.md").write_bytes(b"Modified for this app\n")
            license_path = local / "LICENSE-APACHE"
            license_path.write_bytes(b"Original license\n")
            row = dict(name="renderer", version="0.3.0", license="Apache-2.0", license_file=None,
                       source=None, id="local", manifest_path=str(local / "Cargo.toml"))

            def collect(label):
                dest = root / label
                (dest / "rust-vendor").mkdir(parents=True)
                (dest / "cargo-vendor-config.toml").touch()
                metadata = {"workspace_members": ["app"], "packages": [
                    dict(row, id="app", name="app", manifest_path=str(root / "crates/app/Cargo.toml")), row,
                ]}
                with patch.object(package, "ROOT", root), patch.object(
                    package.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, json.dumps(metadata))
                ):
                    package.rust_notices(dest, {}, dest / "checkpoint.json", {"vendor": True})
                return dest

            dest = collect("ok")
            entry, = json.loads((dest / "rust-license-manifest.json").read_bytes())
            self.assertEqual(entry["name"], "renderer")
            self.assertEqual(entry["notices"], ["LICENSE-APACHE", "NOTICE.md"])
            for name in entry["notices"]:
                self.assertEqual((dest / "rust-licenses/renderer-0.3.0" / name).read_bytes(), (local / name).read_bytes())
            license_path.write_bytes(b"\n")
            with self.assertRaisesRegex(RuntimeError, "No license file"):
                collect("empty")
            license_path.unlink()
            # A change notice on its own is insufficient.
            with self.assertRaisesRegex(RuntimeError, "No license file"):
                collect("missing")
            row["manifest_path"] = str(root / "not_packaged/Cargo.toml")
            with self.assertRaisesRegex(RuntimeError, "outside packaged third_party"):
                collect("outside")

    def test_verify_sdk_files_enforces_path_traversal_checks_on_all_platforms(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            prefix = root / "prefix"
            good = prefix / "bin/mpv-2.dll"
            good.parent.mkdir(parents=True)
            good.write_bytes(b"dll")
            outside = root / "outside.dll"
            outside.write_bytes(b"escape")
            package.verify_sdk_files(prefix, {"bin/mpv-2.dll": package.sha(good)})
            for bad_path in (
                "../outside.dll",
                "bin/../../outside.dll",
                "/etc/passwd",
                "\\Windows\\System32\\kernel32.dll",
                "C:/Windows/System32/kernel32.dll",
                "C:outside.dll",
                "bin\\mpv-2.dll",
                "",
            ):
                with self.subTest(bad_path=bad_path):
                    with self.assertRaisesRegex(RuntimeError, "SDK path outside pinned prefix"):
                        package.verify_sdk_files(prefix, {bad_path: package.sha(outside)})

    def test_alloc_stdlib_requires_the_verified_workspace_license(self):
        with tempfile.TemporaryDirectory() as temp:
            dest = Path(temp)
            (dest / "cargo-vendor-config.toml").touch()
            vendor = dest / "rust-vendor"
            shared = vendor / "alloc-no-stdlib-2.0.4" / "LICENSE"
            shared.parent.mkdir(parents=True)
            notice = b"workspace license\n"

            def collect(version="0.2.4", license_id="BSD-3-Clause"):
                crate = vendor / f"alloc-stdlib-{version}"
                crate.mkdir(exist_ok=True)
                manifest = crate / "Cargo.toml"
                manifest.write_bytes(f'[package]\nname = "alloc-stdlib"\nlicense = "{license_id}"\n'.encode())
                (crate / ".cargo-checksum.json").write_text(
                    json.dumps({"files": {"Cargo.toml": package.sha(manifest)}}), encoding="utf-8")
                row = dict(name="alloc-stdlib", version=version, license=license_id, license_file=None,
                           source="registry+https://github.com/rust-lang/crates.io-index")
                metadata = subprocess.CompletedProcess([], 0, json.dumps({"packages": [row]}))
                with patch.object(package.subprocess, "run", return_value=metadata):
                    package.rust_notices(dest, {}, dest / "checkpoint.json", {"vendor": True})

            with self.assertRaisesRegex(RuntimeError, "Missing shared upstream license"):
                collect()
            shared.write_bytes(notice)
            with self.assertRaisesRegex(RuntimeError, "license checksum mismatch"):
                collect()
            with patch.object(package, "ALLOC_STDLIB_LICENSE_SHA256", hashlib.sha256(notice).hexdigest()):
                with self.assertRaisesRegex(RuntimeError, "No upstream license notice"):
                    collect(version="0.2.5")
                with self.assertRaisesRegex(RuntimeError, "No upstream license notice"):
                    collect(license_id="MIT")
                collect()
            self.assertEqual((dest / "rust-licenses/alloc-stdlib-0.2.4/LICENSE").read_bytes(), notice)
            entry, = json.loads((dest / "rust-license-manifest.json").read_bytes())
            self.assertEqual(entry["notices"], ["LICENSE"])
            self.assertEqual(entry["notice_basis"], "upstream-files")

    def test_rsqlite_vfs_requires_its_exact_locked_workspace_license(self):
        origin = dict(source="registry+https://github.com/rust-lang/crates.io-index",
                      repository="https://github.com/Spxg/sqlite-wasm-rs", license="MIT", license_file=None)
        vfs = dict(origin, name="rsqlite-vfs", version="0.2.0")
        workspace = dict(origin, name="sqlite-wasm-rs", version="0.6.3")
        notice = b"fixture workspace license\n"
        with tempfile.TemporaryDirectory() as temp:
            dest = Path(temp)
            (dest / "cargo-vendor-config.toml").touch()

            def stage(row, license_bytes=None):
                folder = dest / "rust-vendor" / f"{row['name']}-{row['version']}"
                folder.mkdir(parents=True, exist_ok=True)
                manifest = "[package]\n" + "".join(
                    f"{k} = {json.dumps(row[k])}\n" for k in ("name", "version", "license", "repository"))
                (folder / "Cargo.toml").write_text(manifest, encoding="utf-8")
                files = {"Cargo.toml": package.sha(folder / "Cargo.toml")}
                if license_bytes is not None:
                    (folder / "LICENSE").write_bytes(license_bytes)
                    files["LICENSE"] = package.sha(folder / "LICENSE")
                (folder / ".cargo-checksum.json").write_text(json.dumps({"files": files}), encoding="utf-8")

            def collect(member=vfs, sibling=workspace):
                stage(member)
                rows = [member, sibling] if sibling else [member]
                metadata = subprocess.CompletedProcess([], 0, json.dumps({"packages": rows}))
                with patch.object(package.subprocess, "run", return_value=metadata):
                    package.rust_notices(dest, {}, dest / "checkpoint.json", {"vendor": True})

            self.assertNotIn("rsqlite-vfs", package.METADATA_LICENSE_CRATES)
            stage(workspace)
            with self.assertRaisesRegex(RuntimeError, "Missing shared upstream license"):
                collect()
            stage(workspace, notice)
            with self.assertRaisesRegex(RuntimeError, "license checksum mismatch"):
                collect()
            with patch.object(package, "RSQLITE_VFS_LICENSE_SHA256", hashlib.sha256(notice).hexdigest()):
                # A stale vendor directory must not stand in for a resolved sibling.
                with self.assertRaisesRegex(RuntimeError, "No upstream license notice"):
                    collect(sibling=None)
                for change in (dict(version="0.2.1"), dict(license="ISC"), dict(source="git+file:///other"),
                               dict(repository="https://example.invalid/other")):
                    for key, row in (("member", vfs), ("sibling", workspace)):
                        with self.subTest(key=key, change=change), self.assertRaisesRegex(
                                RuntimeError, "No upstream license notice"):
                            collect(**{key: dict(row, **change)})
                collect()
            entry, _ = json.loads((dest / "rust-license-manifest.json").read_bytes())
            self.assertEqual(entry["notices"], ["LICENSE"])
            self.assertEqual(entry["notice_basis"], "upstream-files")
            self.assertEqual((dest / "rust-licenses/rsqlite-vfs-0.2.0/LICENSE").read_bytes(), notice)

    def test_wasmtime_members_keep_declarations_and_require_the_matching_llvm_license(self):
        import rebuild

        self.assertLessEqual(package.WASMTIME_LICENSE_MEMBERS.keys(), package.METADATA_LICENSE_CRATES)
        source = "registry+https://github.com/rust-lang/crates.io-index"
        license_id = "Apache-2.0 WITH LLVM-exception"
        wasm = dict(name="wasmtime", version="51.0.2", source=source, license=license_id,
                    license_file=None, repository="https://github.com/bytecodealliance/wasmtime")
        core = dict(name="wasmtime-internal-core", version="51.0.2", source=source,
                    license=license_id, license_file=None)
        notice = b"fixture Apache terms and LLVM exception\n"
        lock = b'[[package]]\nname="wasmtime-internal-core"\nversion="51.0.2"\n'
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            (root / "cargo-vendor-config.toml").touch()
            records = {}

            def stage(row, files):
                base = row["name"] + "-" + row["version"]
                crate = root / "rust-vendor" / base
                manifest = "[package]\n" + "".join(
                    f'{key} = {json.dumps(row[key])}\n' for key in ("name", "version", "license"))
                checks = {}
                for name, body in {**files, "Cargo.toml": manifest.encode()}.items():
                    path = crate / name
                    path.parent.mkdir(exist_ok=True, parents=True)
                    path.write_bytes(body)
                    checks[name] = package.sha(path)
                (crate / ".cargo-checksum.json").write_text(json.dumps({"files": checks}))
                records[base] = (row, checks)

            def collect(member=core, sibling=wasm):
                rows = [member] + ([sibling] if sibling else [])
                result = subprocess.CompletedProcess([], 0, json.dumps({"packages": rows}))
                with patch.object(package.subprocess, "run", return_value=result):
                    package.rust_notices(root, {}, root / "checkpoint.json", {"vendor": True})

            stage(core, {})
            stage(wasm, {"LICENSE": notice, "NOTICE.txt": b"upstream attribution",
                         "src/runtime/vm/gc/enabled/copying.rs": b"// garbage collector"})
            with self.assertRaisesRegex(RuntimeError, "checksum mismatch"):
                collect()
            with patch.object(package, "WASMTIME_LICENSE_SHA256", hashlib.sha256(notice).hexdigest()):
                for change in (dict(sibling=None), dict(sibling=dict(wasm, repository="https://example.invalid")),
                               dict(sibling=dict(wasm, license="Apache-2.0")),
                               dict(sibling=dict(wasm, source="git+file:///other")),
                               dict(member=dict(core, repository="https://example.invalid")),
                               dict(sibling=dict(wasm, version="51.0.1")), dict(member=dict(core, license="Apache-2.0")),
                               dict(member=dict(core, source="git+file:///other"))):
                    with self.subTest(change=change), self.assertRaisesRegex(RuntimeError, "Wasmtime"):
                        collect(**change)
                collect()
                raw = (root / "rust-license-manifest.json").read_bytes()
                entry, main = json.loads(raw)
                self.assertEqual(entry["notices"], ["Cargo.toml", "LICENSE"])
                self.assertEqual(entry["notice_basis"], "upstream-files")
                self.assertEqual(main["notices"], ["LICENSE", "NOTICE.txt"])
                self.assertEqual((root / "rust-licenses/wasmtime-internal-core-51.0.2/LICENSE").read_bytes(), notice)
                notices = package.tree_hashes(root / "rust-licenses")
                rebuild.verify_notices(raw, lock, records, {}, notices)
                forged = dict(entry, notices=["Cargo.toml"], notice_basis="published-SPDX-declaration")
                with self.assertRaisesRegex(ValueError, "license file list"):
                    rebuild.verify_notices(json.dumps([forged, main]), lock, records, {}, notices)
                records["wasmtime-51.0.2"][1]["LICENSE"] = "0" * 64
                with self.assertRaisesRegex(ValueError, "shared upstream license"):
                    rebuild.verify_notices(raw, lock, records, {}, notices)

    def test_wasmtime_gc_modules_are_kept_out_of_the_license_inventory(self):
        sources = {"src/runtime/vm/gc/enabled/copying.rs", "src/gc/copying.rs", "src/func_environ/gc/copying.rs"}
        sources.update({"src/copying.rs", "src/tests/copying.rs", "nested/NOTICE.RS", "src/license.rs"})
        notices = {"COPYING", "LICENSE", "NOTICE", "LICENSE-Apache-2.0_WITH_LLVM-exception",
                   "nested/NOTICE.txt", "COPYING.LIB", "src/COPYING", "license.spdx"}
        self.assertEqual(package.license_files(sources | notices), notices)

    def test_objc2_foundation_copying_modules_cannot_replace_published_declarations(self):
        import rebuild

        versions = ("0.2.2", "0.3.2")
        self.assertLessEqual({f"objc2-foundation@{version}" for version in versions},
                             package.resolve_metadata_licenses())
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            (root / "cargo-vendor-config.toml").touch()
            records = {}
            rows = []
            for version in versions:
                row = dict(name="objc2-foundation", version=version, source=rebuild.REGISTRY, license="MIT",
                           repository="https://github.com/madsmtm/objc2", license_file=None)
                rows.append(row)
                slug = f"objc2-foundation-{version}"
                crate = root / "rust-vendor" / slug
                (crate / "src/tests").mkdir(parents=True)
                (crate / "Cargo.toml").write_text(
                    f'[package]\nname = "objc2-foundation"\nversion = "{version}"\nlicense = "MIT"\n')
                (crate / "src/copying.rs").write_text("pub trait NSCopying {}")
                (crate / "src/tests/copying.rs").write_text("#[test] fn copy() {}")
                files = package.tree_hashes(crate)
                (crate / ".cargo-checksum.json").write_text(json.dumps({"files": files}))
                records[slug] = (row, files)

            result = subprocess.CompletedProcess([], 0, json.dumps({"packages": rows}))
            with patch.object(package.subprocess, "run", return_value=result):
                package.rust_notices(root, {}, root / "checkpoint.json", {"vendor": True})
            raw = (root / "rust-license-manifest.json").read_bytes()
            notices = package.tree_hashes(root / "rust-licenses")
            self.assertEqual(notices, {f"{slug}/Cargo.toml": files["Cargo.toml"]
                                       for slug, (_, files) in records.items()})
            lock = (package.ROOT / "Cargo.lock").read_bytes()
            # Only the two registry crates are present in the synthetic vendor tree.
            rebuild.verify_notices(raw, lock, records, {}, notices)
            old = json.loads(raw)
            wrong = {}
            for entry in old:
                self.assertEqual(entry["notice_basis"], "published-SPDX-declaration")
                slug = f"objc2-foundation-{entry['version']}"
                entry.update(notice_basis="upstream-files", notices=["src/copying.rs", "src/tests/copying.rs"])
                wrong.update({f"{slug}/{name}": records[slug][1][name] for name in entry["notices"]})
            with self.assertRaisesRegex(ValueError, "Rust license file list"):
                rebuild.verify_notices(json.dumps(old), lock, records, {}, wrong)

    def test_metadata_licenses_require_the_verified_manifest_to_match(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root / "Cargo.lock").write_text(
                '[[package]]\nname = "accesskit_atspi_common"\nversion = "0.19.1"\n', encoding="utf-8")
            (root / "LICENSE-MIT").write_text("test\n", encoding="utf-8")
            dest = root / "out"
            crate = dest / "rust-vendor/accesskit_atspi_common-0.19.1"
            crate.mkdir(parents=True)
            (dest / "cargo-vendor-config.toml").touch()
            fields = {"name": "accesskit_atspi_common", "version": "0.19.1", "license": "MIT OR Apache-2.0"}
            row = dict(fields, source="registry+https://github.com/rust-lang/crates.io-index", license_file=None)
            metadata = subprocess.CompletedProcess([], 0, json.dumps({"packages": [row]}))

            def collect(**overrides):
                manifest = crate / "Cargo.toml"
                declarations = [f'{k} = "{v}"' for k, v in (fields | overrides).items() if v is not None]
                manifest.write_text("[package]\n" + "\n".join(declarations), encoding="utf-8")
                (crate / ".cargo-checksum.json").write_text(
                    json.dumps({"files": {"Cargo.toml": package.sha(manifest)}}), encoding="utf-8")
                with patch.object(package, "ROOT", root), patch.object(package.subprocess, "run", return_value=metadata):
                    package.rust_notices(dest, {}, dest / "checkpoint.json", {"vendor": True})

            for override in ({"name": "other"}, {"version": "0.19.2"}, {"license": "MIT"}, {"license": None}):
                with self.subTest(override=override), self.assertRaisesRegex(RuntimeError, "manifest mismatch"):
                    collect(**override)
            collect()
            entry, = json.loads((dest / "rust-license-manifest.json").read_bytes())
            self.assertEqual(entry["notice_basis"], "published-SPDX-declaration")
            self.assertEqual((dest / "rust-licenses" / crate.name / "Cargo.toml").read_bytes(),
                             (crate / "Cargo.toml").read_bytes())

    def test_metadata_licenses_match_crate_names_across_version_bumps(self):
        resolved = package.resolve_metadata_licenses()
        self.assertTrue(resolved)
        self.assertIn("r-efi", {entry.split("@", 1)[0] for entry in resolved})
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            lock = root / "Cargo.lock"
            lock.write_text(
                '[[package]]\nname = "wasmtime-internal-core"\nversion = "99.1.0"\n'
                '[[package]]\nname = "unlisted-crate"\nversion = "1.0.0"\n',
                encoding="utf-8",
                newline="\n",
            )
            (root / "LICENSE-MIT").write_text("MIT\n", encoding="utf-8", newline="\n")
            self.assertEqual(package.resolve_metadata_licenses(lock), frozenset({"wasmtime-internal-core@99.1.0"}))

            # Verify rust_notices accepts a locked allowlisted crate+version and rejects an unlisted or unlocked one.
            dest = root / "out"
            vendor = dest / "rust-vendor"
            dest.mkdir()
            (dest / "cargo-vendor-config.toml").write_text("", encoding="utf-8", newline="\n")
            crate_dir = vendor / "wasmtime-internal-core-99.1.0"
            crate_dir.mkdir(parents=True)
            cargo_toml = crate_dir / "Cargo.toml"
            cargo_toml.write_text('[package]\nname = "wasmtime-internal-core"\nversion = "99.1.0"\nlicense = "Apache-2.0"\n',
                                  encoding="utf-8", newline="\n")
            (crate_dir / ".cargo-checksum.json").write_text(
                json.dumps({"files": {"Cargo.toml": package.sha(cargo_toml)}}),
                encoding="utf-8",
                newline="\n",
            )
            fake_metadata = subprocess.CompletedProcess([], 0, json.dumps({
                "packages": [{
                    "name": "wasmtime-internal-core",
                    "version": "99.1.0",
                    "source": "registry+https://github.com/rust-lang/crates.io-index",
                    "license": "Apache-2.0",
                    "license_file": None,
                }]
            }), "")
            state = {"vendor": True}
            checkpoint = dest / "package-checkpoint.json"
            with patch.object(package, "ROOT", root), \
                 patch.object(package.subprocess, "run", return_value=fake_metadata):
                package.rust_notices(dest, {}, checkpoint, state)
            self.assertTrue((dest / "rust-licenses/wasmtime-internal-core-99.1.0/Cargo.toml").is_file())
            self.assertNotIn(b"\r", (dest / "rust-license-manifest.json").read_bytes())

            unlisted_dir = vendor / "unlisted-crate-1.0.0"
            unlisted_dir.mkdir(parents=True)
            unlisted_toml = unlisted_dir / "Cargo.toml"
            unlisted_toml.write_text('[package]\nname = "unlisted-crate"\nlicense = "MIT"\n',
                                     encoding="utf-8", newline="\n")
            (unlisted_dir / ".cargo-checksum.json").write_text(
                json.dumps({"files": {"Cargo.toml": package.sha(unlisted_toml)}}),
                encoding="utf-8",
                newline="\n",
            )
            bad_metadata = subprocess.CompletedProcess([], 0, json.dumps({
                "packages": [{
                    "name": "unlisted-crate",
                    "version": "1.0.0",
                    "source": "registry+https://github.com/rust-lang/crates.io-index",
                    "license": "MIT",
                    "license_file": None,
                }]
            }), "")
            with patch.object(package, "ROOT", root), \
                 patch.object(package.subprocess, "run", return_value=bad_metadata):
                with self.assertRaisesRegex(RuntimeError, "No upstream license notice"):
                    package.rust_notices(dest, {}, checkpoint, {"vendor": True})


class PluginV2CiTests(unittest.TestCase):
    def test_ensure_zig_verifies_archive_and_binary_sha256_before_execution_and_recovers(self):
        with tempfile.TemporaryDirectory() as directory:
            ci_dir = Path(directory).resolve()
            target = "x86_64-windows"
            name = f"zig-{target}-{run_plugin_v2_ci.ZIG_VERSION}"
            zig_exe = ci_dir / name / "zig.exe"
            zig_exe.parent.mkdir(parents=True)

            valid_zip_buf = io.BytesIO()
            with zipfile.ZipFile(valid_zip_buf, "w") as zf:
                zf.writestr(f"{name}/zig.exe", b"MZ-valid")
            valid_zip_bytes = valid_zip_buf.getvalue()
            valid_digest = hashlib.sha256(valid_zip_bytes).hexdigest()
            archive = ci_dir / f"{name}.zip"
            archive.write_bytes(valid_zip_bytes)
            zig_exe.write_bytes(b"MZ-valid")

            # 1. Valid archive + matching zig.exe bytes: skip download and re-extraction.
            with patch.dict(run_plugin_v2_ci.ZIG, {target: ("zip", valid_digest)}), \
                 patch.object(run_plugin_v2_ci, "_zig_binary_valid", return_value=True) as valid_mock, \
                 patch.object(run_plugin_v2_ci, "_download_zig") as dl_mock:
                self.assertEqual(run_plugin_v2_ci.ensure_zig(ci_dir, target), zig_exe)
                dl_mock.assert_not_called()
                valid_mock.assert_called_once_with(zig_exe)

            # 2. Tampered cached zig.exe on disk: NEVER execute tampered bytes; re-extract from verified archive.
            zig_exe.write_bytes(b"MZ-tampered")
            seen_bytes = []

            def check_zig_only_after_restore(candidate):
                seen_bytes.append(candidate.read_bytes())
                return candidate.read_bytes() == b"MZ-valid"

            with patch.dict(run_plugin_v2_ci.ZIG, {target: ("zip", valid_digest)}), \
                 patch.object(run_plugin_v2_ci, "_zig_binary_valid", side_effect=check_zig_only_after_restore), \
                 patch.object(run_plugin_v2_ci, "_download_zig") as dl_mock:
                self.assertEqual(run_plugin_v2_ci.ensure_zig(ci_dir, target), zig_exe)
                dl_mock.assert_not_called()
                self.assertEqual(seen_bytes, [b"MZ-valid"])
                self.assertEqual(zig_exe.read_bytes(), b"MZ-valid")

            # 3. Corrupt zip on disk: remove corrupt zip, re-download, and extract cleanly.
            zig_exe.unlink()
            archive.write_bytes(b"not a valid zip archive")

            def fake_download(dest_archive, expected_digest):
                self.assertEqual(expected_digest, valid_digest)
                dest_archive.write_bytes(valid_zip_bytes)

            with patch.dict(run_plugin_v2_ci.ZIG, {target: ("zip", valid_digest)}), \
                 patch.object(run_plugin_v2_ci, "_download_zig", side_effect=fake_download) as dl_mock, \
                 patch.object(run_plugin_v2_ci, "_zig_binary_valid", return_value=True):
                resolved = run_plugin_v2_ci.ensure_zig(ci_dir, target)
                self.assertEqual(resolved, zig_exe)
                self.assertEqual(zig_exe.read_bytes(), b"MZ-valid")
                dl_mock.assert_called_once()

    def test_zig_slow_transfer_discards_partial_and_rechecks_pinned_mirror(self):
        ci = run_plugin_v2_ci
        data = b"pinned archive"
        with tempfile.TemporaryDirectory() as directory:
            archive = Path(directory) / "zig-x86_64-linux-0.14.1.tar.xz"
            with (
                patch.object(ci.urllib.request, "urlopen", side_effect=[
                    io.BytesIO(b"partial"), io.BytesIO(data)
                ]) as fetch,
                patch.object(ci.time, "monotonic", side_effect=[0, 91, 100, 101]),
                patch.object(ci.time, "sleep"),
            ):
                ci._download_zig(archive, hashlib.sha256(data).hexdigest())
            self.assertEqual([c.args[0] for c in fetch.call_args_list],
                             [f"{url}/{archive.name}" for url in ci.ZIG_SOURCES[:2]])
            self.assertEqual(list(archive.parent.iterdir()), [archive])
            self.assertEqual(archive.read_bytes(), data)

    def test_download_zig_retries_only_transient_network_errors(self):
        payload = b"pinned zig archive"
        digest = hashlib.sha256(payload).hexdigest()

        def dns_failure():
            return urllib.error.URLError("nodename nor servname provided, or not known")

        def http_error(code):
            return urllib.error.HTTPError("https://ziglang.org/download/", code, "status", None, None)

        attempts_max = run_plugin_v2_ci.ZIG_DOWNLOAD_ATTEMPTS
        cases = [
            ("dns, then 503, then success", [dns_failure(), http_error(503), io.BytesIO(payload)], None, 3),
            ("dns on every attempt", [dns_failure() for _ in range(attempts_max)], urllib.error.URLError, attempts_max),
            ("404 is permanent", [http_error(404)], urllib.error.HTTPError, 1),
            ("digest mismatch is never retried", [io.BytesIO(b"tampered")], RuntimeError, 1),
        ]
        for label, responses, expected_error, attempts in cases:
            with self.subTest(label), tempfile.TemporaryDirectory() as directory:
                archive = Path(directory) / f"zig-x86_64-macos-{run_plugin_v2_ci.ZIG_VERSION}.tar.xz"
                with patch.object(run_plugin_v2_ci.urllib.request, "urlopen", side_effect=responses) as urlopen, \
                     patch.object(run_plugin_v2_ci.time, "sleep") as sleep, \
                     contextlib.redirect_stderr(io.StringIO()):
                    if expected_error is None:
                        run_plugin_v2_ci._download_zig(archive, digest)
                    else:
                        with self.assertRaises(expected_error):
                            run_plugin_v2_ci._download_zig(archive, digest)
                self.assertEqual(urlopen.call_count, attempts)
                self.assertEqual(
                    [call.args for call in sleep.call_args_list],
                    [(run_plugin_v2_ci.ZIG_DOWNLOAD_RETRY_SECONDS * n,) for n in range(1, attempts)],
                )
                # No .part leftovers; the archive exists only after a verified download.
                self.assertEqual(
                    sorted(p.name for p in Path(directory).iterdir()),
                    [archive.name] if expected_error is None else [],
                )
                if expected_error is None:
                    self.assertEqual(archive.read_bytes(), payload)

        transient = run_plugin_v2_ci._is_transient_download_error
        self.assertTrue(transient(TimeoutError("The read operation timed out")))
        self.assertTrue(transient(ConnectionResetError()))
        self.assertTrue(transient(http_error(429)))
        self.assertFalse(transient(OSError(28, "No space left on device")))

    def test_configure_mpv_env_leaves_posix_unset_and_defaults_only_on_windows(self):
        with tempfile.TemporaryDirectory() as directory:
            sdk = Path(directory).resolve() / "media-sdk/prefix"
            (sdk / "lib").mkdir(parents=True)
            (sdk / "bin").mkdir(parents=True)

            # macOS / Linux with unset MPV_LIB_DIR: must stay unset so iris-mpv/build.rs finds Homebrew.
            posix_env = run_plugin_v2_ci.configure_mpv_env({"PATH": "/usr/bin"}, windows=False)
            self.assertNotIn("MPV_LIB_DIR", posix_env)
            self.assertEqual(posix_env["PATH"], "/usr/bin")

            # macOS / Linux with explicit caller MPV_LIB_DIR: preserved verbatim.
            explicit_posix = run_plugin_v2_ci.configure_mpv_env(
                {"MPV_LIB_DIR": "/custom/mpv/lib", "PATH": "/usr/bin"}, windows=False
            )
            self.assertEqual(explicit_posix["MPV_LIB_DIR"], "/custom/mpv/lib")

            # Windows with unset MPV_LIB_DIR: defaults to target/deps/mpv and prepends PATH.
            win_default = run_plugin_v2_ci.configure_mpv_env({"PATH": r"C:\Windows\System32"}, windows=True)
            self.assertEqual(win_default["MPV_LIB_DIR"], str(run_plugin_v2_ci.ROOT / "target/deps/mpv"))
            self.assertTrue(win_default["PATH"].startswith(win_default["MPV_LIB_DIR"] + os.pathsep))

            # Windows with SDK prefix/lib: prepends prefix/bin ahead of prefix/lib.
            win_sdk = run_plugin_v2_ci.configure_mpv_env(
                {"MPV_LIB_DIR": str(sdk / "lib"), "PATH": r"C:\Windows\System32"}, windows=True
            )
            self.assertEqual(
                win_sdk["PATH"].split(os.pathsep)[:2],
                [str(sdk / "bin"), str(sdk / "lib")],
            )

    def test_parse_workspace_test_executables_extracts_all_host_v2_bins(self):
        host_manifest = Path(self.enterContext(tempfile.TemporaryDirectory())) / "Cargo.toml"
        host_manifest.write_text('[package]\nname="iris-plugin-host"\n', encoding="utf-8")
        host_manifest = str(host_manifest)
        other_manifest = str(run_plugin_v2_ci.ROOT / "examples/plugins/watch-stats/Cargo.toml")
        lines = [
            "non-json cargo notice",
            json.dumps({
                "reason": "compiler-artifact",
                "manifest_path": other_manifest,
                "target": {"kind": ["cdylib", "rlib"], "name": "iris_example_watch_stats"},
                "profile": {"test": True},
                "executable": "/target/debug/deps/iris_example_watch_stats-111",
            }),
            json.dumps({
                "reason": "compiler-artifact",
                "manifest_path": host_manifest,
                "target": {"kind": ["lib"], "name": "iris_plugin_host"},
                "profile": {"test": False},
                "executable": None,
            }),
            json.dumps({
                "reason": "compiler-artifact",
                "manifest_path": host_manifest,
                "target": {"kind": ["lib"], "name": "iris_plugin_host"},
                "profile": {"test": True},
                "executable": "/target/debug/deps/iris_plugin_host-abc",
            }),
        ]
        for test_name in (
            "plugin_v2_contracts",
            "plugin_v2_read_memory",
            "plugin_v2_official",
            "plugin_v2_examples",
        ):
            lines.append(json.dumps({
                "reason": "compiler-artifact",
                "manifest_path": host_manifest,
                "target": {"kind": ["test"], "name": test_name},
                "profile": {"test": True},
                "executable": f"/target/debug/deps/{test_name}-xyz",
            }))

        parsed = run_plugin_v2_ci.parse_workspace_test_executables("\n".join(lines))
        self.assertEqual(parsed["iris-plugin-host", "lib"], Path("/target/debug/deps/iris_plugin_host-abc"))
        self.assertEqual(parsed["iris-plugin-host", "plugin_v2_examples"], Path("/target/debug/deps/plugin_v2_examples-xyz"))
        self.assertEqual(
            set(parsed), {("iris-example-watch-stats", "lib")} | {("iris-plugin-host", t) for t in run_plugin_v2_ci.PLUGIN_SUITES}
        )

        with self.assertRaisesRegex(RuntimeError, "plugin_v2_examples"):
            run_plugin_v2_ci.parse_workspace_test_executables("\n".join(lines[:-1]))


class CheckProjectHelperTests(unittest.TestCase):
    def test_strip_comments_preserves_urls_raw_strings_lifetimes_and_escaped_quotes(self):
        src = (
            'const URL: &\'static str = "https://example.com/a//b"; // trailing use super::*;\n'
            'const RAW: &str = r#"/* keep */ // keep "https://x""#;\n'
            'const SLASH: char = \'/\'; /* outer /* nested */ still comment use super::*; */ let ok = 1;\n'
            'fn is_quote(c: char) -> bool { matches!(c,\'\\\'\'|\'"\') } // strip after escaped quote: iris_mpv\n'
        )
        stripped = check_project.strip_comments(src)
        self.assertIn('"https://example.com/a//b"', stripped)
        self.assertIn('r#"/* keep */ // keep "https://x""#', stripped)
        self.assertIn("let ok = 1;", stripped)
        self.assertIn("matches!(c,'\\''|'\"')", stripped)
        self.assertNotIn("use super::*;", stripped)
        self.assertNotIn("iris_mpv", stripped)

    def test_module_cycle_analyzer_expands_nested_use_trees_aliases_and_excludes_tests(self):
        expanded = check_project.expand_use_tree(
            "super::{alpha, beta::{self, gamma as g, delta::{self as d, eps::*}}, zeta as _}"
        )
        self.assertEqual(
            expanded,
            [
                "super::alpha",
                "super::beta",
                "super::beta::gamma",
                "super::beta::delta",
                "super::beta::delta::eps::*",
                "super::zeta",
            ],
        )

        with tempfile.TemporaryDirectory() as directory:
            crates_dir = Path(directory) / "crates"
            src = crates_dir / "demo/src"
            (src / "b/sub").mkdir(parents=True)
            (src / "lib.rs").write_text(
                "pub mod a;\npub mod b;\npub mod c;\npub mod d;\n#[cfg(test)]\nmod test_util;\n",
                encoding="utf-8",
            )
            # `a` imports `b` and `c` via nested braces + aliases + pub use; fake string & #[cfg(test)] must be ignored.
            (src / "a.rs").write_text(
                'pub use crate::{b::{self as b_mod, Sub as _}, c::Item as CItem};\n'
                'const FAKE: &str = "use crate::d::Fake; crate::d::call()";\n'
                "#[cfg(test)]\nuse crate::d::OnlyInTest;\n"
                "#[cfg(test)]\nmod tests {\n    use super::super::d;\n    fn t() { crate::d::noop(); }\n}\n",
                encoding="utf-8",
            )
            # `b/sub/leaf.rs` (depth 3: mod_chain = [b, sub, leaf]) reaches `c` via `super::super::super::c`.
            (src / "b/mod.rs").write_text("pub mod sub;\n", encoding="utf-8")
            (src / "b/sub/mod.rs").write_text("pub mod leaf;\n", encoding="utf-8")
            (src / "b/sub/leaf.rs").write_text(
                "use super::super::super::{c::{helper as h}};\npub fn run() { h(); }\n",
                encoding="utf-8",
            )
            # Standalone test files (`tests.rs`, `test_util.rs`) referencing `a` must not create cycles.
            (src / "c.rs").write_text("pub fn helper() {}\n#[cfg(test)]\nmod tests;\n", encoding="utf-8")
            (src / "c/tests.rs").parent.mkdir(parents=True, exist_ok=True)
            (src / "tests.rs").write_text("use crate::a;\n", encoding="utf-8")
            (src / "test_util.rs").write_text("use crate::a;\n", encoding="utf-8")
            (src / "d.rs").write_text("pub fn noop() {}\n", encoding="utf-8")

            nodes, edges = check_project.extract_crate_module_edges(src)
            self.assertEqual(nodes, {"a", "b", "c", "d"})
            self.assertEqual(edges, {("a", "b"), ("a", "c"), ("b", "c")})
            self.assertEqual(check_project.tarjan_sccs(nodes, edges), [])
            check_project.check_module_cycle_ratchet(crates_dir, baseline={})

            # Introduce `c -> a` cycle edge via qualified path; ratchet must fail and print SCCs & cycle edges.
            (src / "c.rs").write_text("pub fn helper() { crate::a::touch(); }\n", encoding="utf-8")
            with self.assertRaises(AssertionError) as ctx_new:
                check_project.check_module_cycle_ratchet(crates_dir, baseline={})
            msg_new = str(ctx_new.exception)
            self.assertIn("[a, b, c]", msg_new)
            self.assertIn("c -> a", msg_new)
            self.assertIn("New cycle edges", msg_new)

            exact_baseline = {"demo": frozenset({("a", "b"), ("a", "c"), ("b", "c"), ("c", "a")})}
            check_project.check_module_cycle_ratchet(crates_dir, baseline=exact_baseline)

            # Resolve `c -> a` without tightening baseline; one-way ratchet must fail!
            (src / "c.rs").write_text("pub fn helper() {}\n", encoding="utf-8")
            with self.assertRaises(AssertionError) as ctx_resolved:
                check_project.check_module_cycle_ratchet(crates_dir, baseline=exact_baseline)
            self.assertIn("Resolved cycle edges", str(ctx_resolved.exception))

        # Repository baseline counts match reviewed audit numbers.
        self.assertEqual(len(check_project.KNOWN_MODULE_CYCLE_EDGES["iris-plugin-host"]), 0)
        self.assertEqual(len(check_project.KNOWN_MODULE_CYCLE_EDGES["iris-core"]), 0)
        self.assertEqual(len(check_project.KNOWN_MODULE_CYCLE_EDGES["iris-app"]), 0)

    def test_ui_submodule_cycle_ratchet_enforces_one_way_shrink_and_tracks_nested_paths(self):
        with tempfile.TemporaryDirectory() as directory:
            ui_dir = Path(directory) / "apps/desktop/src/ui"
            (ui_dir / "kit/sub").mkdir(parents=True)
            (ui_dir / "mod.rs").write_text(
                "mod alpha;\nmod beta;\nmod kit;\n#[cfg(test)]\nmod contract_tests;\n",
                encoding="utf-8",
            )
            # `alpha` imports `beta` via `super::` and ignores #[cfg(test)] references to `kit`.
            (ui_dir / "alpha.rs").write_text(
                "use super::beta::helper;\n"
                "#[cfg(test)]\nmod tests { use crate::ui::kit; }\n",
                encoding="utf-8",
            )
            # `beta` imports `kit` via `crate::ui::kit`.
            (ui_dir / "beta.rs").write_text(
                "pub fn helper() { crate::ui::kit::render(); }\n",
                encoding="utf-8",
            )
            # `kit/sub/leaf.rs` has mod_chain [ui, kit, sub, leaf]; `super::super::super::alpha` reaches `alpha`.
            (ui_dir / "kit/mod.rs").write_text("pub mod sub;\npub fn render() {}\n", encoding="utf-8")
            (ui_dir / "kit/sub/mod.rs").write_text("pub mod leaf;\n", encoding="utf-8")
            (ui_dir / "kit/sub/leaf.rs").write_text("pub fn ping() {}\n", encoding="utf-8")
            (ui_dir / "tests.rs").write_text("use crate::ui::alpha;\n", encoding="utf-8")

            nodes, edges = check_project.extract_ui_submodule_edges(ui_dir)
            self.assertEqual(nodes, {"alpha", "beta", "kit"})
            self.assertEqual(edges, {("alpha", "beta"), ("beta", "kit")})
            check_project.check_ui_submodule_cycles(ui_dir, baseline=frozenset())

            # Introduce cycle edge `kit -> alpha` from nested submodule; ratchet must reject immediately.
            (ui_dir / "kit/sub/leaf.rs").write_text(
                "use super::super::super::alpha;\npub fn ping() { let _ = alpha::helper; }\n",
                encoding="utf-8",
            )
            with self.assertRaises(AssertionError) as ctx_new:
                check_project.check_ui_submodule_cycles(ui_dir, baseline=frozenset())
            self.assertIn("[alpha, beta, kit]", str(ctx_new.exception))
            self.assertIn("New UI cycle edges", str(ctx_new.exception))
            self.assertIn("kit -> alpha", str(ctx_new.exception))

            exact_baseline = frozenset({("alpha", "beta"), ("beta", "kit"), ("kit", "alpha")})
            check_project.check_ui_submodule_cycles(ui_dir, baseline=exact_baseline)

            # Resolve `kit -> alpha` without shrinking baseline; one-way ratchet must prompt removal.
            (ui_dir / "kit/sub/leaf.rs").write_text("pub fn ping() {}\n", encoding="utf-8")
            with self.assertRaises(AssertionError) as ctx_resolved:
                check_project.check_ui_submodule_cycles(ui_dir, baseline=exact_baseline)
            self.assertIn("Resolved UI cycle edges", str(ctx_resolved.exception))
            self.assertIn("KNOWN_UI_CYCLE_EDGES", str(ctx_resolved.exception))

        # Live workspace `apps/desktop/src/ui/` must match KNOWN_UI_CYCLE_EDGES exactly.
        check_project.check_ui_submodule_cycles(RELEASE_DIR.parents[1] / "apps/desktop/src/ui")

    def test_bidi_parity_guard_checks_exact_codepoints_and_rejects_duplicates(self):
        canonical_base = (
            "pub const fn is_bidi_format(ch: char) -> bool {\n"
            "    matches!(ch, '\\u{061C}' | '\\u{200E}'..='\\u{200F}' | "
            "'\\u{202A}'..='\\u{202E}' | '\\u{2066}'..='\\u{2069}' | '\\u{FEFF}')\n"
            "}\n"
        )
        canonical_api = (
            "pub const fn is_bidi_control(c: char) -> bool {\n"
            "    matches!(c, '\\u{061C}' | '\\u{200E}' | '\\u{200F}' | "
            "'\\u{202A}'..='\\u{202E}' | '\\u{2066}'..='\\u{2069}' | '\\u{FEFF}')\n"
            "}\n"
        )
        check_project.check_bidi_parity_sources(canonical_base, canonical_api)

        drifted_api = (
            "pub const fn is_bidi_control(c: char) -> bool {\n"
            "    matches!(c, '\\u{202A}'..='\\u{202E}' | '\\u{2066}'..='\\u{2069}')\n"
            "}\n"
        )
        with self.assertRaisesRegex(AssertionError, r"U\+061C.*U\+FEFF"):
            check_project.check_bidi_parity_sources(canonical_base, drifted_api)

        # Live repository Bidi parity and single-source ownership must pass.
        check_project.check_bidi_parity(check_project.ROOT)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # Missing `crates/iris-base/src/text.rs` baseline must fail closed (never skip silently).
            with self.assertRaisesRegex(AssertionError, r"text\.rs missing"):
                check_project.check_bidi_parity(root)

            (root / "crates/iris-base/src").mkdir(parents=True)
            (root / "crates/iris-base/src/text.rs").write_text(canonical_base, encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, r"manifest\.rs missing"):
                check_project.check_bidi_parity(root)

            (root / "crates/iris-api/src").mkdir(parents=True)
            (root / "crates/iris-core/src").mkdir(parents=True)
            (root / "apps/desktop/src").mkdir(parents=True)
            (root / "tools/cli/src").mkdir(parents=True)
            (root / "crates/iris-api/src/manifest.rs").write_text(canonical_api, encoding="utf-8")
            # Test-only definitions and inline ranges under #[cfg(test)] are allowed; production duplicates are rejected.
            (root / "crates/iris-core/src/clean.rs").write_text(
                "#[cfg(test)]\nmod tests {\n"
                "    fn is_bidi_format(c: char) -> bool { matches!(c, '\\u{202A}'..='\\u{202E}') }\n"
                "}\n",
                encoding="utf-8",
            )
            check_project.check_bidi_parity(root)

            for dup_rel in (
                "crates/iris-core/src/inline_dup.rs",
                "apps/desktop/src/inline_dup.rs",
                "tools/cli/src/inline_dup.rs",
            ):
                dup_path = root / dup_rel
                dup_path.write_text(
                    "pub fn bad(c: char) -> bool { matches!(c, '\\u{202A}'..='\\u{202E}' | '\\u{2066}'..='\\u{2069}') }\n",
                    encoding="utf-8",
                )
                with self.subTest(inline_dup=dup_rel), self.assertRaisesRegex(AssertionError, "inline Bidi range literal"):
                    check_project.check_bidi_parity(root)
                dup_path.unlink()

            for dup_rel in (
                "crates/iris-core/src/dup.rs",
                "apps/desktop/src/dup.rs",
                "tools/cli/src/dup.rs",
            ):
                dup_path = root / dup_rel
                dup_path.write_text(
                    "fn is_bidi_control(c: char) -> bool { matches!(c, '\\u{202A}'..='\\u{202E}') }\n",
                    encoding="utf-8",
                )
                with self.subTest(fn_dup=dup_rel), self.assertRaisesRegex(AssertionError, "Duplicate Bidi filter"):
                    check_project.check_bidi_parity(root)
                dup_path.unlink()

    def test_vendored_d3d11_patch_guard_tracks_pinned_gpui_version(self):
        # Live workspace must pass.
        check_project.check_vendored_d3d11_patch(RELEASE_DIR.parents[1])

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text(
                '[workspace.dependencies]\ngpui = { version = "=0.4.0", default-features = false }\n',
                encoding="utf-8",
            )
            # Clean exit path: neither patch entry nor vendored directory exists.
            check_project.check_vendored_d3d11_patch(root)

            vendored_dir = root / "third_party/gpui_renderer_d3d11"
            vendored_dir.mkdir(parents=True)
            vendored_toml = vendored_dir / "Cargo.toml"
            vendored_toml.write_text(
                '[package]\nname = "gpui_renderer_d3d11"\nversion = "0.4.0"\n'
                '[target.\'cfg(target_os = "windows")\'.dependencies.gpui]\nversion = "=0.4.0"\n'
                '[target.\'cfg(target_os = "windows")\'.dependencies.gpui_util]\nversion = "=0.4.0"\n',
                encoding="utf-8",
            )
            # Orphaned vendored directory without [patch.crates-io] fails.
            with self.assertRaisesRegex(AssertionError, "Orphaned"):
                check_project.check_vendored_d3d11_patch(root)

            # Matching [patch.crates-io] and versions pass.
            (root / "Cargo.toml").write_text(
                '[workspace.dependencies]\ngpui = { version = "=0.4.0", default-features = false }\n'
                '[patch.crates-io]\ngpui_renderer_d3d11 = { path = "third_party/gpui_renderer_d3d11" }\n',
                encoding="utf-8",
            )
            check_project.check_vendored_d3d11_patch(root)

            # Bumping root gpui without rebasing vendored package version fails.
            (root / "Cargo.toml").write_text(
                '[workspace.dependencies]\ngpui = { version = "=0.5.0", default-features = false }\n'
                '[patch.crates-io]\ngpui_renderer_d3d11 = { path = "third_party/gpui_renderer_d3d11" }\n',
                encoding="utf-8",
            )
            with self.assertRaisesRegex(AssertionError, r"0\.4\.0.*0\.5\.0"):
                check_project.check_vendored_d3d11_patch(root)

            # Package version matches, but nested gpui_util dependency drifted.
            vendored_toml.write_text(
                '[package]\nname = "gpui_renderer_d3d11"\nversion = "0.5.0"\n'
                '[target.\'cfg(target_os = "windows")\'.dependencies.gpui]\nversion = "=0.5.0"\n'
                '[target.\'cfg(target_os = "windows")\'.dependencies.gpui_util]\nversion = "=0.4.0"\n',
                encoding="utf-8",
            )
            with self.assertRaisesRegex(AssertionError, "gpui_util"):
                check_project.check_vendored_d3d11_patch(root)

    def test_subprocess_readers_tolerate_non_utf8_gbk_bytes_without_readerthread_errors(self):
        # Simulate Chinese Windows GBK stderr (e.g. `所在位置` starts with byte 0xCB) under UTF-8 mode.
        proc = subprocess.run(
            [sys.executable, "-c", "import sys; sys.stderr.buffer.write(bytes([0xcb, 0xf9, 0x0a]))"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=True,
        )
        self.assertIsNotNone(proc.stderr)
        self.assertIn("\ufffd", proc.stderr)

    def test_clippy_denies_old_exemptions_and_missing_side_effect_rules(self):
        with self.assertRaisesRegex(AssertionError, "disallowed_"):
            check_project.check_disallowed_lint_suppressions(
                Path("crates/iris/src/video/mod.rs"),
                "#![allow(clippy::disallowed_types, clippy::disallowed_methods)]\n",
            )
        valid_player_mod = (
            "impl Session {\n"
            "    #[allow(clippy::disallowed_methods)]\n"
            "    pub fn render_handle(&self) {}\n"
            "    #[allow(clippy::disallowed_methods)]\n"
            "    pub fn video_recovery(&self) {}\n"
            "}\n"
        )
        with self.assertRaisesRegex(AssertionError, "disallowed_"):
            check_project.check_disallowed_lint_suppressions(Path("crates/iris-core/src/player/mod.rs"), valid_player_mod)
        for bad_rel, bad_src in (
            (
                Path("crates/iris-core/src/player/mod.rs"),
                valid_player_mod + "#[allow(clippy::disallowed_methods)]\npub fn extra() {}\n",
            ),
            (
                Path("crates/iris-core/src/player/mod.rs"),
                "#[allow(clippy::disallowed_types)]\npub fn render_handle(&self) {}\n",
            ),
            (
                Path("crates/iris-plugin-host/tests/player_scoped_plugin.rs"),
                "#![allow(clippy::disallowed_types)]\n",
            ),
            (
                Path("crates/iris-app/tests/player_scoped_plugin/main.rs"),
                "#![allow(clippy::disallowed_types)]\n",
            ),
            (
                Path("crates/iris-app/src/lib.rs"),
                "#[allow(clippy::disallowed_methods)]\npub fn bad() {}\n",
            ),
            (
                Path("crates/iris-plugin-host/src/ui.rs"),
                "#[allow(clippy::disallowed_types)]\nstruct S;\n",
            ),
            (
                Path("crates/iris-plugin-host/tests/plugin_v2_contracts.rs"),
                "#[expect(clippy::disallowed_methods)]\nfn t() {}\n",
            ),
            (
                Path("crates/iris-base/src/net/http_client.rs"),
                "#[allow(clippy::disallowed_types)]\nstruct S;\n",
            ),
            (
                Path("apps/desktop/src/ui/mod.rs"),
                "#[allow(clippy::style)]\nfn sneaky() {}\n",
            ),
            (
                Path("apps/desktop/src/ui/mod.rs"),
                "#![expect(\n    clippy::pedantic,\n    clippy::all,\n)]\n",
            ),
        ):
            with self.subTest(rel=bad_rel), self.assertRaisesRegex(AssertionError, "disallowed_"):
                check_project.check_disallowed_lint_suppressions(bad_rel, bad_src)
        check_project.check_disallowed_lint_suppressions(
            Path("apps/desktop/src/ui/mod.rs"),
            "// #[allow(clippy::style)]\nconst S: &str = \"#[allow(clippy::all)]\";\n#[allow(clippy::too_many_arguments)]\nfn ok() {}\n",
        )

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copy2(check_project.ROOT / "Cargo.toml", root)
            cases = {
                "apps/desktop": ("std::thread::sleep", "std::sync::mpsc::Receiver::recv", "std::env::set_var"),
                "crates/iris-app": ("std::net::TcpStream", "std::fs::read", "std::process::Command"),
                "crates/iris-core": ("std::fs::File", "std::process::exit"),
                "crates/iris-script": (
                    "std::fs::File",
                    "std::net::TcpStream",
                    "std::net::UdpSocket",
                    "std::process::Command",
                    "std::fs::read",
                    "std::thread::sleep",
                    "std::process::exit",
                    "std::env::var",
                    "std::env::var_os",
                    "std::env::vars",
                ),
            }
            for rel in cases:
                (root / rel).mkdir(parents=True)
                shutil.copy2(check_project.ROOT / rel / "clippy.toml", root / rel)
            check_project.check_clippy_disallowed_configs(root)
            for rel, names in cases.items():
                path = root / rel / "clippy.toml"
                original = path.read_text(encoding="utf-8")
                for name in names:
                    with self.subTest(name=name), self.assertRaisesRegex(AssertionError, name):
                        path.write_text(original.replace(name, "removed"), encoding="utf-8")
                        check_project.check_clippy_disallowed_configs(root)
                path.write_text(original, encoding="utf-8")

    def test_default_features_cannot_reach_devtools_through_alias_or_normal_dependency(self):
        pkgs = {
            "iris": {"features": {"default": ["shell"], "shell": [], "devtools": ["model/devtools"]},
                     "dependencies": [{"name": "iris-app", "rename": "model", "kind": None}]},
            "iris-app": {"features": {"diagnostics": ["iris-core/devtools"]},
                         "dependencies": [{"name": "iris-core"}]},
            "iris-core": {"features": {"devtools": []}},
        }
        pkgs.update({name: {"features": {}} for name in ("iris-media", "iris-mpv", "iris-base")})
        check_project.check_devtools_gates(pkgs, check_project.ROOT)
        for name in pkgs:
            bad = {**pkgs, name: {"features": {"default": ["devtools"]}}}
            with self.assertRaisesRegex(AssertionError, "enables devtools by default"):
                check_project.check_default_devtools(bad)
        for child in ("devtools", "model/devtools", "model/diagnostics"):
            pkgs["iris"]["features"]["shell"] = [child]
            with self.subTest(child=child), self.assertRaisesRegex(AssertionError, "enables devtools by default"):
                check_project.check_default_devtools(pkgs)
        dep = pkgs["iris"]["dependencies"][0]
        pkgs["iris"]["features"]["shell"] = []
        dep["features"] = ["diagnostics"]
        with self.assertRaisesRegex(AssertionError, "iris-core enables devtools"):
            check_project.check_default_devtools(pkgs)
        dep["kind"] = "dev"
        check_project.check_default_devtools(pkgs)
        dep.update(kind=None, optional=True)
        pkgs["iris"]["features"]["shell"] = ["model?/devtools"]
        check_project.check_default_devtools(pkgs)
        pkgs["iris"]["features"]["shell"].append("dep:model")
        with self.assertRaisesRegex(AssertionError, "enables devtools by default"):
            check_project.check_default_devtools(pkgs)

    def test_release_profile_cannot_enable_control_via_debug_assertions(self):
        pkgs = {name: {"features": {}} for name in check_project.CONTROL_CRATES}
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for section in ("release", "release.package.iris"):
                (root / "Cargo.toml").write_text(f"[profile.{section}]\ndebug-assertions = true\n", encoding="utf-8")
                with self.assertRaisesRegex(AssertionError, "debug assertions"):
                    check_project.check_devtools_gates(pkgs, root)

    def test_only_non_release_cfg_can_protect_the_control_channel(self):
        guard = '#[cfg(any(debug_assertions, feature = "devtools"))]'
        for rel, item in (
            ("crates/iris/src/main.rs", 'let c = std::env::var_os(r#"IRIS_CONTROL"#);'),
            ("crates/iris/src/debug.rs", "pub(crate) fn control_channel() {}"),
            ("apps/desktop/src/ui/mod.rs", "mod debug_cmd;"),
            ("apps/desktop/src/ui/window_manager.rs", "if let Some(pipe) = debug::control_channel() {}"),
            ("crates/iris-core/src/player/mod.rs", "pub fn debug_property() {}"),
        ):
            with self.subTest(rel=rel):
                check_project.check_control_gate(rel, guard + item)
                check_project.check_control_gate(rel, guard.replace("#[", "#![") + item)
                check_project.check_control_gate(rel, '#[cfg(test)] mod tests { ' + item + ' }')
                check_project.check_control_gate(rel, '#[cfg(any(test,debug_assertions))]' + item)
                check_project.check_control_gate(rel, 'const EXAMPLE: &str = r##"' + item + '"##;')
                for unsafe in (f"// {guard}\n", guard + "fn unrelated() {}",
                               '#[cfg(not(feature = "devtools"))]',
                               '#[cfg(any(feature = "devtools", target_os = "windows"))]'):
                    with self.assertRaisesRegex(AssertionError, "missing devtools cfg gate"):
                        check_project.check_control_gate(rel, unsafe + item)

    def test_lock_poisoning_gate_checks_production_code_only(self):
        rel = Path("crates/iris-core/src/demo.rs")
        clean = (
            "fn ok(m: &Mutex<u8>) -> u8 { *m.lock().unwrap_or_else(PoisonError::into_inner) }\n"
            "// m.lock().unwrap() in a comment is fine\n"
            "#[cfg(test)]\n"
            "mod tests {\n"
            "    #[test] fn t() { let _ = M.lock().unwrap(); }\n"
            "}\n"
        )
        check_project.check_lock_poisoning(rel, clean)
        for bad in (
            "fn f() { let _ = M.lock().unwrap(); }\n",
            "fn f() { let _ = R.read()\n        .expect(\"poisoned\"); }\n",
            "fn f() { *R.write().unwrap() = 1; }\n",
        ):
            with self.assertRaisesRegex(AssertionError, "unwraps a lock result"):
                check_project.check_lock_poisoning(rel, bad)

    def test_lock_result_bound_to_a_local(self):
        rel = Path("crates/iris-core/src/demo.rs")
        for bad in (
            "let result = m.lock(); let _guard = result.unwrap();",
            "let result: LockResult<_> = m.lock();\n let _guard = result.unwrap();",
            'let mut got = self.data.read();\ntrace!();\n got .expect("poison");',
            "let r = m.write(); { let r = other(); r.unwrap(); } r.unwrap()",
        ):
            with self.subTest(bad=bad), self.assertRaisesRegex(AssertionError, "unwraps a lock result"):
                check_project.check_lock_poisoning(rel, "fn f() { " + bad + " }")
        for safe in (
            "let r = m.lock(); r.unwrap_or_else(PoisonError::into_inner);",
            "let r = m.lock(); let r = other(); r.unwrap();",
            "let r = m.lock(); { let r = other(); r.unwrap(); }",
            "{ let r = m.lock(); } r.unwrap();",
            "let r = m.lock(); self.r.unwrap(); other.unwrap();",
            'let r = m.lock(); /* r.unwrap(); */ let s = r#"r.expect()"#;',
        ):
            with self.subTest(safe=safe):
                check_project.check_lock_poisoning(rel, "fn f() { " + safe + " }")

    def test_future_incompat_gate_allows_only_known_dependency_warnings(self):
        block = (
            "The package `block v0.1.6` currently triggers the following future incompatibility lints:\n"
            "> \x1b[1m\x1b[33mwarning\x1b[0m\x1b[1m: static of uninhabited type\x1b[0m\n"
            ">   --> block-0.1.6/src/lib.rs:64:5\n"
            ">    = warning: this was previously accepted by the compiler but is being phased out\n"
        )
        proc_macro = (
            "The package `proc-macro-error2 v2.0.1` currently triggers the following future incompatibility lints:\n"
            "> warning[E0365]: extern crate `proc_macro` is private and cannot be re-exported\n"
        )

        def check(per_package):
            with tempfile.TemporaryDirectory() as directory:
                report = Path(directory) / "report.json"
                report.write_text(json.dumps({"version": 0, "reports": [{"id": 1, "per_package": per_package}]}), encoding="utf-8")
                check_project.check_future_incompatibilities(report)

        check({"block@0.1.6": block})
        for bad in (
            {"proc-macro-error2@2.0.1": proc_macro},
            {"block@0.1.7": block},
            {"block@0.1.6": block + "> warning: another lint\n"},
            {"block@0.1.6": proc_macro},
        ):
            with self.assertRaisesRegex(RuntimeError, "Unexpected Cargo future incompatibility"):
                check(bad)

    def test_standalone_tests_rs_classified_as_test_file(self):
        self.assertTrue(check_project.is_standalone_test_file(Path("examples/plugins/baidupan/src/tests.rs"), Path("examples/plugins/baidupan/src/tests.rs")))
        self.assertTrue(check_project.is_standalone_test_file(Path("apps/desktop/src/ui/contract_tests.rs"), Path("apps/desktop/src/ui/contract_tests.rs")))
        self.assertTrue(check_project.is_standalone_test_file(Path("crates/iris-plugin-host/src/test_support.rs"), Path("crates/iris-plugin-host/src/test_support.rs")))
        self.assertFalse(check_project.is_standalone_test_file(Path("crates/iris/src/debug.rs"), Path("crates/iris/src/debug.rs")))

    def test_thread_spawn_gate_rejects_unregistered_threads(self):
        rel_registry = Path("crates/iris-base/src/rt/mod.rs")
        rel_other = Path("crates/iris-core/src/demo.rs")
        check_project.check_thread_spawns(rel_registry, 'fn ok() { let _ = std::thread::Builder::new(); }\n')
        check_project.check_thread_spawns(
            rel_other,
            "fn ok() {}\n#[cfg(test)]\nmod tests { #[test] fn t() { let _ = std::thread::spawn(|| {}); } }\n",
        )
        for bad in (
            "fn f() { let _ = std::thread::spawn(|| {}); }\n",
            'fn f() { let _ = std::thread::Builder::new().name("x".into()).spawn(|| {}); }\n',
            "use std::thread::spawn;\nfn f() {}\n",
        ):
            with self.assertRaisesRegex(AssertionError, "unregistered OS thread"):
                check_project.check_thread_spawns(rel_other, bad)

    def test_thread_module_aliases(self):
        rel = Path("crates/iris-core/src/demo.rs")
        for bad in (
            "use std::thread as t; fn f() { t::spawn(|| ()); }",
            "use std::{sync::Mutex, thread as os}; fn f() { os :: Builder::new(); }",
            "use std::thread::{self as os, sleep}; fn f() { os::scope(|_| ()); }",
            "use std::thread as worker; use worker::spawn as start;",
        ):
            with self.subTest(bad=bad), self.assertRaisesRegex(AssertionError, "unregistered OS thread"):
                check_project.check_thread_spawns(rel, bad)
        for safe in (
            "use std::thread as t; fn f() { t::sleep(duration); task::spawn(f); }",
            "use runtime::task as t; fn f() { t::spawn(f); }",
            "use std::thread as t; fn f() { lib::t::spawn(f); }",
            'use std::thread as t; fn f() { /* t::spawn */ let s = "t::Builder"; }',
            "use std::thread as t; #[cfg(test)] fn f() { t::spawn(f); }",
            "fn a() { use std::thread as t; t::yield_now(); } fn b() { use rt as t; t::spawn(f); }",
        ):
            with self.subTest(safe=safe):
                check_project.check_thread_spawns(rel, safe)

    def test_gpui_gate_reports_only_the_offending_branch(self):
        tree = (
            "iris-app v0.0.2 (/src/iris-app)\n"
            "├── iris-core v0.0.2\n"
            "│   └── safe v1.0.0\n"
            "└── fixture-helper v0.0.2\n"
            "    ├── safe v1.0.0 (*)\n"
            "    └── gpui-tools v1.0.0\n"
        )
        check_project.check_no_transitive_gpui(tree)
        for forbidden_crate in ("gpui", "gpui_platform_macos", "gpui_platform_windows", "gpui-macros"):
            with self.subTest(crate=forbidden_crate), self.assertRaises(AssertionError) as ctx:
                check_project.check_no_transitive_gpui(tree + f"        └── {forbidden_crate} v0.3.0 (*)\n")
            self.assertIn(f"iris-app -> fixture-helper -> gpui-tools -> {forbidden_crate}", str(ctx.exception))
            self.assertNotIn("safe", str(ctx.exception))
            self.assertNotIn("iris-core", str(ctx.exception))
        with self.assertRaisesRegex(AssertionError, "iris-app -> gpui"):
            check_project.check_no_transitive_gpui("iris-app v0.0.2\n└── gpui v0.3.0\n")
        with self.assertRaisesRegex(AssertionError, "gpui"):
            check_project.check_no_transitive_gpui("unknown prefix gpui v0.3.0\n")

    def test_gpui_gate_tracks_renames_and_target_specific_dev_and_build_edges(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name, deps in (
                (
                    "iris-app",
                    "[target.'cfg(target_os = \"none\")'.dev-dependencies]\n"
                    'helper = { path = "../helper" }\n',
                ),
                ("helper", '[dependencies]\nwidget = { path = "../widget" }\n'),
                ("widget", '[build-dependencies]\nui = { package = "gpui", path = "../gpui" }\n'),
                ("gpui", ""),
            ):
                crate = root / name
                (crate / "src").mkdir(parents=True)
                (crate / "src/lib.rs").touch()
                (crate / "Cargo.toml").write_text(
                    f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n{deps}', encoding="utf-8"
                )
            tree = subprocess.run(
                ["cargo", "tree", "--offline", *check_project.IRIS_APP_TREE_ARGS],
                cwd=root / "iris-app", check=True, capture_output=True, text=True,
                encoding="utf-8", errors="replace",
            ).stdout
            with self.assertRaises(AssertionError) as ctx:
                check_project.check_no_transitive_gpui(tree)
            self.assertIn(
                "iris-app [dev-dependencies] -> helper -> widget [build-dependencies] -> gpui", str(ctx.exception)
            )

    def test_run_cargo_tree_never_retries_online(self):
        extra = check_project.IRIS_APP_TREE_ARGS
        cmd = ["cargo", "tree", "--offline", "--locked", *extra]
        with patch.object(check_project.subprocess, "run", return_value=subprocess.CompletedProcess(
                cmd, 0, stdout="iris-app v0.0.2", stderr="")) as run:
            self.assertEqual(check_project.run_cargo_tree(extra), "iris-app v0.0.2")
            self.assertEqual(run.call_args.args[0], cmd)
            self.assertEqual(run.call_count, 1)
        for err in ("cache empty", "stale Cargo.lock"):
            with self.subTest(err=err), patch.object(check_project.subprocess, "run",
                    return_value=subprocess.CompletedProcess(cmd, 101, stdout="", stderr=err)) as run:
                with contextlib.redirect_stderr(io.StringIO()) as log, self.assertRaises(subprocess.CalledProcessError) as ctx:
                    check_project.run_cargo_tree(extra)
                self.assertIn("--prepare", log.getvalue())
                self.assertEqual(ctx.exception.cmd, cmd)
                self.assertEqual(run.call_count, 1)
                self.assertIn(err, ctx.exception.stderr)

    def test_prepare_is_explicit_and_never_runs_checks(self):
        with patch.object(sys, "argv", ["check-project.py", "--prepare"]), \
                patch.object(check_project.subprocess, "run") as run:
            check_project.main()
        self.assertEqual(run.call_count, 5)
        self.assertEqual(run.call_args_list[0].args[0][3:], check_project.IRIS_APP_TREE_ARGS)
        self.assertEqual(run.call_args_list[1].args[0][3:], check_project.IRIS_MEDIA_TREE_ARGS)
        self.assertIn("iris-plugin-sdk", run.call_args_list[2].args[0])
        self.assertIn(check_project.SDK_FIXTURE_MANIFEST, run.call_args_list[3].args[0])
        self.assertIn("crates/iris-plugin-sdk/examples/viewer/Cargo.toml", run.call_args_list[4].args[0])
        for call in run.call_args_list:
            self.assertEqual(call.args[0][:3], ["cargo", "tree", "--locked"])
            self.assertNotIn("--offline", call.args[0])
            self.assertTrue(call.kwargs["check"])

    def test_tool_thread_entry_is_explicit_scoped_and_independent_of_host(self):
        entry = Path("tools/cli/src/workers.rs")
        scoped = "fn work() { std::thread::scope(|s| { s.spawn(|| {}); }); }"
        with self.assertRaisesRegex(AssertionError, "reviewed tool entry") as error:
            check_project.check_thread_spawns(entry, scoped)
        self.assertNotIn("iris_base", str(error.exception))
        with patch.object(check_project, "TOOL_THREAD_ENTRIES", {entry.as_posix()}):
            check_project.check_thread_spawns(entry, scoped)
            for extra in ("std::thread::spawn(|| {});", "use std::thread as t; t::Builder::new();", scoped):
                with self.subTest(extra=extra), self.assertRaisesRegex(AssertionError, "unregistered OS thread"):
                    check_project.check_thread_spawns(entry, scoped + extra)
            with self.assertRaisesRegex(AssertionError, "reviewed tool entry"):
                check_project.check_thread_spawns(Path("tools/cli/src/main.rs"), scoped)
            with self.assertRaisesRegex(AssertionError, "iris_base"):
                check_project.check_thread_spawns(Path("apps/desktop/src/workers.rs"), scoped)

    def test_cycle_guard_discovers_nested_and_root_packages(self):
        for directory in ("plugins/bundled/team/iris-plugin-webdav", "tools/team/sample", "sdk"):
            with self.subTest(directory=directory), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                pkg = root / directory
                src = pkg / "src"
                src.mkdir(parents=True)
                manifest = pkg / "Cargo.toml"
                manifest.write_text('[package]\nname = "sample"\nversion = "0.0.1"\n')
                check_project.check_workspace_manifests(root, {"sample": {"manifest_path": manifest}})
                (src / "main.rs").write_text("mod config;\nmod modal;\nfn main() {}\n")
                (src / "config.rs").write_text("use crate::modal;\n")
                (src / "modal.rs").write_text("pub fn show() {}\n")
                check_project.check_rust_sources(root)
                (src / "modal.rs").write_text("use crate::config;\n")
                with self.assertRaisesRegex(AssertionError, "New cycle edges"):
                    check_project.check_rust_sources(root)

    def test_only_the_frozen_webdav_path_may_retain_its_measured_edges(self):
        src = check_project.ROOT / "crates/iris-plugin-webdav/src"
        nodes, edges = check_project.extract_crate_module_edges(src)
        known = {("config", "modal"), ("modal", "config")}
        self.assertEqual(check_project.FROZEN_WEBDAV_CYCLE_EDGES, known)
        cycles = check_project.tarjan_sccs(nodes, edges)
        self.assertEqual(cycles, [["config", "modal"]])
        with tempfile.TemporaryDirectory() as tmp, patch.object(check_project, "ROOT", Path(tmp)):
            root = Path(tmp) / "crates"
            src = root / "iris-plugin-webdav/src"
            src.mkdir(parents=True)
            (src / "lib.rs").write_text("mod config;\nmod modal;\nmod new;\n")
            (src / "config.rs").write_text("use crate::modal;\n")
            (src / "modal.rs").write_text("use crate::config;\nuse crate::new;\n")
            check_project.check_module_cycle_ratchet(root)
            (src / "new.rs").write_text("use crate::modal;\n")
            with self.assertRaisesRegex(AssertionError, "New cycle edges"):
                check_project.check_module_cycle_ratchet(root)
            (src / "modal.rs").write_text("pub fn show() {}\n")
            with self.assertRaisesRegex(AssertionError, "Resolved cycle edges"):
                check_project.check_module_cycle_ratchet(root)
            with patch.object(check_project, "FROZEN_WEBDAV_CYCLE_EDGES", frozenset()):
                check_project.check_module_cycle_ratchet(root)
                (src / "modal.rs").write_text("use crate::config;\n")
                with self.assertRaisesRegex(AssertionError, "New cycle edges"):
                    check_project.check_module_cycle_ratchet(root)

    def test_plugin_manifest_never_disables_cycle_check(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pkg = root / "plugins/bundled/iris-plugin-webdav"
            src = pkg / "src"
            src.mkdir(parents=True)
            (pkg / "plugin.json").write_text("{}")
            (src / "lib.rs").write_text("mod config;\nmod modal;\n")
            (src / "config.rs").write_text("use crate::modal;\n")
            (src / "modal.rs").write_text("pub fn show() {}\n")
            check_project.check_rust_sources(root)
            (src / "modal.rs").write_text("use crate::config;\n")
            with self.assertRaisesRegex(AssertionError, "New cycle edges"):
                check_project.check_rust_sources(root)


class GuestPolicyDriftTests(unittest.TestCase):
    """Guest crates copy host policies; check-project must notice when a copy drifts."""

    def read(self, rel):
        return (RELEASE_DIR.parents[1] / rel).read_text(encoding="utf-8")

    def test_webdav_media_tables_match_core_and_drift_is_rejected(self):
        core = json.loads(self.read("scripts/fixtures/iris-next-resources.json"))["extensions"]
        webdav = self.read("crates/iris-plugin-webdav/src/media.rs")
        check_project.check_webdav_media_extensions(core, webdav)
        with self.assertRaisesRegex(AssertionError, "Kind::Video"):
            check_project.check_webdav_media_extensions(core, webdav.replace('| "mpeg"', ""))
        for ext in core["LOCAL_PREVIEW_EXT"]:
            with self.subTest(ext=ext), self.assertRaisesRegex(AssertionError, "Kind::Photo"):
                check_project.check_webdav_media_extensions(core, webdav.replace('"bmp"', f'"bmp" | "{ext}"'))
        with self.assertRaisesRegex(AssertionError, "Kind::Audio"):
            check_project.check_webdav_media_extensions(core, webdav.replace('"wma"', '"wma" | "mka"'))
        with self.assertRaisesRegex(AssertionError, "subtitle"):
            check_project.check_webdav_media_extensions(core, webdav.replace('"ass"', '"ass" | "smi"'))

    def test_bounded_json_validators_stay_identical_and_drift_is_rejected(self):
        base = self.read("crates/iris-base/src/bounded_json.rs")
        sdk = self.read("crates/iris-plugin-sdk/src/json.rs")
        api = self.read("crates/iris-api/src/v2/mod.rs")
        check_project.check_bounded_json_in_sync(base, sdk, api)
        with self.assertRaisesRegex(AssertionError, "drifted"):
            check_project.check_bounded_json_in_sync(
                base, sdk.replace('Err(de::Error::custom("duplicate key"))', "Ok(())"), api
            )
        with self.assertRaisesRegex(AssertionError, "JSON_DEPTH_LIMIT"):
            check_project.check_bounded_json_in_sync(
                base.replace("JSON_DEPTH_LIMIT: usize = 32", "JSON_DEPTH_LIMIT: usize = 64"), sdk, api
            )

    def test_file_association_extensions_stay_synced_with_core_and_drift_is_rejected(self):
        core = json.loads(self.read("scripts/fixtures/iris-next-resources.json"))["extensions"]
        iss = self.read("scripts/release/windows-installer.iss")
        pkg = self.read("scripts/release/package.py")
        check_project.check_file_association_extensions(core, iss, pkg)

        expected = (
            core["VIDEO_EXT"]
            + core["PHOTO_EXT"]
            + core["LOCAL_PREVIEW_EXT"]
            + core["AUDIO_EXT"]
        )
        self.assertEqual(list(check_windows_installer.EXTENSIONS), expected)
        self.assertEqual(len(check_windows_installer.OPEN_WITH), len(expected))

        with self.assertRaisesRegex(AssertionError, "windows-installer.iss extensions"):
            check_project.check_file_association_extensions(core, iss.replace(" wma ", " "), pkg)
        with self.assertRaisesRegex(AssertionError, "windows-installer.iss extensions"):
            check_project.check_file_association_extensions(core, iss.replace(" wma ", " wma mka "), pkg)
        with self.assertRaisesRegex(AssertionError, "trailing space"):
            check_project.check_file_association_extensions(core, iss.replace(' wma "', ' wma"'), pkg)
        with self.assertRaisesRegex(AssertionError, "package.py MEDIA_EXTENSIONS"):
            check_project.check_file_association_extensions(core, iss, pkg.replace('"wma",', ""))
        with self.assertRaisesRegex(AssertionError, "windows-installer.iss extensions"):
            check_project.check_file_association_extensions(dict(core, AUDIO_EXT=[]), iss, pkg)

    def test_macos_stage_payload_declares_utis_and_all_media_extensions(self):
        import plistlib

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            built = root / "iris-bin"
            worker = root / "iris-pdf-worker"
            built.write_bytes(b"mach-o")
            worker.write_bytes(b"mach-o-pdf-worker")
            payload = root / "Iris.app"
            package.stage_payload(payload, built, False, "0.0.6", pdf_worker=worker)
            self.assertEqual((payload / "Contents/MacOS/iris-pdf-worker").read_bytes(), b"mach-o-pdf-worker")
            self.assertFalse((payload / "Contents/MacOS/iris-pdf-worker.sha256").exists())
            self.assertEqual(
                (payload / "Contents/Resources/iris-pdf-worker.sha256").read_text(encoding="utf-8").strip(),
                package.sha(payload / "Contents/MacOS/iris-pdf-worker"),
            )
            plist = plistlib.loads((payload / "Contents/Info.plist").read_bytes())
            self.assertEqual(plist["CFBundleIconFile"], "AppIcon")
            bundled_icon = payload / "Contents/Resources/AppIcon.icns"
            self.assertTrue(bundled_icon.is_file())
            self.assertEqual(bundled_icon.read_bytes(), (package.ROOT / "Resources/AppIcon.icns").read_bytes())
            # Compliance tree must copy cleanly beside AppIcon.icns inside Contents/Resources/.
            notices = root / "notices"
            notices.mkdir()
            (notices / "LICENSE-MIT").write_text("mit\n", encoding="utf-8")
            shutil.copytree(notices, payload / "Contents/Resources/compliance")
            self.assertTrue((payload / "Contents/Resources/compliance/LICENSE-MIT").is_file())
            doc_types = plist["CFBundleDocumentTypes"]
            utis = [u for entry in doc_types for u in entry.get("LSItemContentTypes", [])]
            exts = [e for entry in doc_types for e in entry.get("CFBundleTypeExtensions", [])]
            self.assertEqual(utis, ["public.movie", "public.audio", "public.image"])
            self.assertEqual(exts, list(package.MEDIA_EXTENSIONS))
            self.assertIn("mkv", exts)
            imported_utis = [entry["UTTypeIdentifier"] for entry in plist["UTImportedTypeDeclarations"]]
            self.assertTrue(imported_utis, "macOS Info.plist must declare UTImportedTypeDeclarations")
            self.assertEqual(set(imported_utis), set(package.thumbnails.IMPORTED_TYPES.values()))
            for uti in imported_utis:
                self.assertIn(uti, package.thumbnails.CONTENT_TYPES)
            self.assertIn("heic", exts)
            self.assertIn("flac", exts)

    def test_macos_stage_payload_fails_closed_when_app_icon_missing(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            built = root / "iris-bin"
            worker = root / "iris-pdf-worker"
            built.write_bytes(b"mach-o")
            worker.write_bytes(b"mach-o-pdf-worker")
            payload = root / "Iris.app"
            with patch.object(package, "ROOT", root):
                with self.assertRaisesRegex(RuntimeError, "macOS application icon missing"):
                    package.stage_payload(payload, built, False, "0.0.6", pdf_worker=worker)

    def test_app_icons_are_valid_transparent_rgba_multi_resolution_assets(self):
        import struct

        inputs = package.application_inputs()
        self.assertIn("Resources/AppIcon.svg", inputs)
        self.assertIn("Resources/AppIcon.icns", inputs)
        self.assertIn("apps/desktop/app.ico", inputs)

        svg_text = (package.ROOT / "Resources/AppIcon.svg").read_text(encoding="utf-8").strip()
        self.assertTrue(svg_text.startswith("<svg ") and svg_text.endswith("</svg>"))

        for svg_path in ("Resources/AppIcon-windows.svg", "Resources/AppIcon-windows-small.svg"):
            self.assertIn(svg_path, inputs)
            svg_text = (package.ROOT / svg_path).read_text(encoding="utf-8").strip()
            self.assertTrue(svg_text.startswith("<svg ") and svg_text.endswith("</svg>"))

        def parse_png_ihdr(data):
            self.assertEqual(data[:8], b"\x89PNG\r\n\x1a\n")
            ihdr_len, ihdr_tag = struct.unpack_from(">I4s", data, 8)
            self.assertEqual((ihdr_len, ihdr_tag), (13, b"IHDR"))
            width, height, bit_depth, color_type = struct.unpack_from(">IIBB", data, 16)
            return width, height, bit_depth, color_type

        # Verify macOS Resources/AppIcon.icns binary structure, TOC, and 16..1024 RGBA PNGs.
        icns_path = package.ROOT / "Resources/AppIcon.icns"
        raw = icns_path.read_bytes()
        magic, total_len = struct.unpack_from(">4sI", raw, 0)
        self.assertEqual(magic, b"icns")
        self.assertEqual(total_len, len(raw))
        pos = 8
        toc_entries = None
        seen_chunks = []
        chunk_sizes = {}
        while pos < len(raw):
            tag, clen = struct.unpack_from(">4sI", raw, pos)
            self.assertGreaterEqual(clen, 8)
            self.assertLessEqual(pos + clen, len(raw))
            body = raw[pos + 8:pos + clen]
            if tag == b"TOC ":
                self.assertEqual(len(body) % 8, 0)
                toc_entries = [
                    struct.unpack_from(">4sI", body, off)
                    for off in range(0, len(body), 8)
                ]
            else:
                seen_chunks.append((tag, clen))
                w, h, bit_depth, color_type = parse_png_ihdr(body)
                self.assertEqual((w, h, bit_depth, color_type), (w, w, 8, 6))
                chunk_sizes[tag] = w
            pos += clen
        self.assertEqual(pos, len(raw))
        self.assertEqual(toc_entries, seen_chunks)
        expected_icns = {
            b"icp4": 16,
            b"ic11": 32,
            b"icp5": 32,
            b"ic12": 64,
            b"ic07": 128,
            b"ic13": 256,
            b"ic08": 256,
            b"ic14": 512,
            b"ic09": 512,
            b"ic10": 1024,
        }
        self.assertEqual(chunk_sizes, expected_icns)

        if sys.platform == "darwin":
            with tempfile.TemporaryDirectory() as directory:
                iconset = Path(directory) / "AppIcon.iconset"
                subprocess.run(
                    ["/usr/bin/iconutil", "-c", "iconset", str(icns_path), "-o", str(iconset)],
                    check=True,
                    capture_output=True,
                )
                extracted = sorted(p.name for p in iconset.glob("*.png"))
                self.assertIn("icon_16x16.png", extracted)
                self.assertIn("icon_512x512@2x.png", extracted)

        # Verify Windows apps/desktop/app.ico hybrid binary structure:
        # 16..128 as standard 32-bit BGRA BMP/DIB (with 1-bit AND mask) and 256 as 32-bit RGBA PNG.
        ico_raw = (package.ROOT / "apps/desktop/app.ico").read_bytes()
        reserved, ico_type, count = struct.unpack_from("<HHH", ico_raw, 0)
        self.assertEqual((reserved, ico_type), (0, 1))
        ico_sizes = []
        for idx in range(count):
            w_b, h_b, pal, res, planes, bpp, sz, off = struct.unpack_from("<BBBBHHII", ico_raw, 6 + idx * 16)
            dim = 256 if w_b == 0 else w_b
            self.assertEqual((w_b, pal, res, planes, bpp), (h_b, 0, 0, 1, 32))
            self.assertLessEqual(off + sz, len(ico_raw))
            chunk = ico_raw[off:off + sz]
            if dim == 256:
                w, h, bit_depth, color_type = parse_png_ihdr(chunk)
                self.assertEqual((w, h, bit_depth, color_type), (256, 256, 8, 6))
            else:
                bi_size, bi_w, bi_h, bi_planes, bi_bpp, bi_comp, bi_img = struct.unpack_from("<IiiHHII", chunk, 0)
                xor_len = dim * dim * 4
                and_stride = ((dim + 31) // 32) * 4
                and_len = and_stride * dim
                self.assertEqual((bi_size, bi_w, bi_h, bi_planes, bi_bpp, bi_comp), (40, dim, dim * 2, 1, 32, 0))
                self.assertEqual(len(chunk), 40 + xor_len + and_len)
                self.assertIn(bi_img, (0, xor_len, xor_len + and_len))
                xor_data = chunk[40:40 + xor_len]
                and_data = chunk[40 + xor_len:]
                alphas = xor_data[3::4]
                self.assertEqual(min(alphas), 0)
                self.assertEqual(max(alphas), 255)
                if dim == 48:
                    # Guard against excessive Windows icon padding (#241).
                    opaque_columns = [i % dim for i, alpha in enumerate(alphas) if alpha > 0]
                    self.assertGreaterEqual(max(opaque_columns) - min(opaque_columns) + 1, dim * 0.92)
                # #241: check the silver blade against a light Start Menu background.
                # On this straight edge the old double-painted chassis made the
                # perimeter up to 46 levels darker than the adjacent interior.
                for row in range(dim // 4, dim // 2):
                    start = row * dim
                    edge = start + next(i for i, a in enumerate(alphas[start:start + dim]) if a)
                    brightness = []
                    for pixel in range(edge, edge + 3):
                        b, g, r, alpha = struct.unpack_from("4B", xor_data, pixel * 4)
                        brightness.append(255 - alpha + (b + g + r) * alpha / (3 * 255))
                    # Allow for the beveled rim of the detailed SVG above 32px.
                    for outer, inner in zip(brightness, brightness[1:]):
                        self.assertLessEqual(inner - outer, 12 if dim <= 32 else 24, (dim, row))
                # Verify AND mask bit matches (alpha == 0) on every pixel and padding bits are zero.
                for row in range(dim):
                    mask_row = and_data[row * and_stride:(row + 1) * and_stride]
                    for col in range(dim):
                        alpha = xor_data[(row * dim + col) * 4 + 3]
                        mask_bit = (mask_row[col >> 3] >> (7 - (col & 7))) & 1
                        self.assertEqual(mask_bit, 1 if alpha == 0 else 0)
                    for pad_bit in range(dim, and_stride * 8):
                        self.assertEqual((mask_row[pad_bit >> 3] >> (7 - (pad_bit & 7))) & 1, 0)
            ico_sizes.append(dim)
        self.assertEqual(ico_sizes, [16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 80, 96, 128, 256])

    def test_windows_installer_script_configures_setup_icon_and_shell_icon_refresh(self):
        iss_raw = (package.ROOT / "scripts/release/windows-installer.iss").read_bytes()
        self.assertNotIn(b"\n", iss_raw.replace(b"\r\n", b""), "windows-installer.iss must keep CRLF line endings")
        iss = iss_raw.decode("utf-8")
        self.assertIn("#ifndef AppIcon", iss)
        self.assertIn("SetupIconFile={#AppIcon}", iss)
        self.assertIn('Name: "{group}\\Iris"; Filename: "{app}\\iris.exe"; WorkingDir: "{app}"; IconFilename: "{app}\\iris.exe"; IconIndex: 0', iss)
        self.assertIn('Name: "{userdesktop}\\Iris"; Filename: "{app}\\iris.exe"; WorkingDir: "{app}"; IconFilename: "{app}\\iris.exe"; IconIndex: 0; Tasks: desktopicon', iss)
        self.assertIn('Name: "{userdesktop}\\Iris"; Filename: "{app}\\iris.exe"; WorkingDir: "{app}"; IconFilename: "{app}\\iris.exe"; IconIndex: 0; Check: ShouldRefreshExistingDesktopShortcut', iss)
        ie4_line = next(line for line in iss.splitlines() if "ie4uinit.exe" in line)
        self.assertIn("-show", ie4_line)
        self.assertIn("runhidden", ie4_line)
        self.assertNotIn("skipifsilent", ie4_line)
        self.assertIn("SHChangeNotify@shell32.dll", iss)
        self.assertIn("SHCNE_UPDATEITEM = $00002000", iss)
        self.assertIn("SHCNE_ASSOCCHANGED = $08000000", iss)
        self.assertIn("WizardNoIcons", iss)
        self.assertIn("User Pinned\\TaskBar\\Iris.lnk", iss)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            iscc = root / "ISCC.exe"
            iscc.write_bytes(b"MZ")
            with patch.object(package, "ROOT", root), \
                 patch.object(package, "_which_trusted", return_value=iscc):
                with self.assertRaisesRegex(RuntimeError, "Windows application icon missing"):
                    package.build_installer(root / "payload", root / "out", "iris", "0.0.1", False)

    def test_macos_delta_upgrade_adds_app_icon_and_updates_info_plist(self):
        import plistlib

        delta_spec = spec_from_file_location("build_delta_icon_test", RELEASE_DIR / "build-delta.py")
        delta_mod = module_from_spec(delta_spec)
        delta_spec.loader.exec_module(delta_mod)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            # Include an incompressible unchanged dylib (like real libmpv/FFmpeg) so delta is smaller than full.
            unchanged_dylib = hashlib.sha512(b"fake-dylib-seed").digest()
            dylib_chunks = bytearray()
            block = unchanged_dylib
            while len(dylib_chunks) < 1_500_000:
                block = hashlib.sha512(block).digest()
                dylib_chunks.extend(block)
            dylib_bytes = bytes(dylib_chunks)

            # Construct a v0.0.19-like macOS bundle without AppIcon.icns or CFBundleIconFile.
            old_stage = root / "old"
            old_app = old_stage / "Iris.app"
            (old_app / "Contents/MacOS").mkdir(parents=True)
            (old_app / "Contents/Frameworks").mkdir(parents=True)
            (old_app / "Contents/Resources/compliance").mkdir(parents=True)
            (old_app / "Contents/MacOS/iris").write_bytes(b"mach-o-binary-" * 8000)
            (old_app / "Contents/Frameworks/libmpv.2.dylib").write_bytes(dylib_bytes)
            (old_app / "Contents/Resources/compliance/LICENSE-MIT").write_text("mit\n", encoding="utf-8")
            with (old_app / "Contents/Info.plist").open("wb") as fh:
                plistlib.dump({"CFBundleExecutable": "iris", "CFBundleShortVersionString": "0.0.19"}, fh)

            # Construct the new bundle via stage_payload().
            new_stage = root / "new"
            new_app = new_stage / "Iris.app"
            built = root / "iris-new"
            worker = root / "iris-pdf-worker"
            built.write_bytes(b"mach-o-binary-" * 8000 + b"v20")
            worker.write_bytes(b"mach-o-pdf-worker")
            package.stage_payload(new_app, built, False, "0.0.20", pdf_worker=worker)
            (new_app / "Contents/Frameworks/libmpv.2.dylib").write_bytes(dylib_bytes)
            (new_app / "Contents/Resources/compliance").mkdir()
            (new_app / "Contents/Resources/compliance/LICENSE-MIT").write_text("mit\n", encoding="utf-8")

            def pack_zip(stage_dir, zip_path):
                with zipfile.ZipFile(zip_path, "w", zipfile.ZIP_DEFLATED) as zf:
                    for item in sorted(stage_dir.rglob("*")):
                        if item.is_file():
                            zf.write(item, item.relative_to(stage_dir))

            old_zip = root / "Iris-0.0.19-macos-arm64.zip"
            new_zip = root / "Iris-0.0.20-macos-arm64.zip"
            delta_zip = root / "Iris-0.0.20-macos-arm64-from-0.0.19.delta.zip"
            pack_zip(old_stage, old_zip)
            pack_zip(new_stage, new_zip)

            meta = delta_mod.build_delta_archive(
                old_zip,
                new_zip,
                delta_zip,
                "0.0.19",
                "0.0.20",
                "macos-arm64",
                max_ratio=1.0,
            )
            self.assertIsNotNone(meta)
            with zipfile.ZipFile(delta_zip, "r") as zf:
                manifest = json.loads(zf.read("delta-manifest.json").decode("utf-8"))
            by_path = {entry["path"]: entry for entry in manifest["entries"]}
            self.assertEqual(by_path["Contents/Resources/AppIcon.icns"]["op"], "replace")
            self.assertEqual(by_path["Contents/Info.plist"]["op"], "replace")
            self.assertEqual(by_path["Contents/Resources/compliance/LICENSE-MIT"]["op"], "copy")


class MediaFixtureScriptTests(unittest.TestCase):
    def test_make_webp_test_media_rejects_missing_explicit_icc_overrides_without_falling_back(self):
        saved = {}

        class FakeImg:
            def save(self, path, **kwargs):
                saved[Path(path).name] = kwargs.get("icc_profile")

        fake_pil = types.ModuleType("PIL")
        fake_pil.features = types.SimpleNamespace(check=lambda name: name == "webp")
        fake_pil.Image = types.SimpleNamespace(new=lambda *_a, **_k: FakeImg())
        fake_pil.ImageCms = types.SimpleNamespace(
            createProfile=lambda _name: object(),
            ImageCmsProfile=lambda _p: types.SimpleNamespace(tobytes=lambda: b"srgb-bytes"),
        )
        with tempfile.TemporaryDirectory() as directory, patch.dict(sys.modules, {"PIL": fake_pil}):
            root = Path(directory).resolve()
            out = root / "icc"
            out.mkdir()
            (out / "p3.icc").write_bytes(b"fallback-p3")
            (out / "adobergb.icc").write_bytes(b"fallback-adobe")

            for flag in ("--display-p3", "--adobe-rgb"):
                err = io.StringIO()
                with contextlib.redirect_stderr(err), self.assertRaises(SystemExit) as ctx:
                    make_webp_test_media.main(["--output", str(out), flag, str(root / "missing.icc")])
                self.assertEqual(ctx.exception.code, 2)
                self.assertIn(f"{flag} ICC profile not found", err.getvalue())
                self.assertFalse(saved)

            custom_p3 = root / "custom-p3.icc"
            custom_adobe = root / "custom-adobe.icc"
            custom_p3.write_bytes(b"explicit-p3")
            custom_adobe.write_bytes(b"explicit-adobe")
            with contextlib.redirect_stdout(io.StringIO()):
                make_webp_test_media.main([
                    "--output", str(out),
                    "--display-p3", str(custom_p3),
                    "--adobe-rgb", str(custom_adobe),
                ])
            self.assertEqual(saved["red-p3-webp.webp"], b"explicit-p3")
            self.assertEqual(saved["red-adobergb-webp.webp"], b"explicit-adobe")


class LatestManifestScriptTests(unittest.TestCase):
    def test_release_notes_include_only_the_requested_version(self):
        text = (
            "# Changelog\n\n## [Unreleased]\n\nPending\n"
            "## [v0.0.110] — 2026-01-23\n\nAnother release\n"
            "## [v0.0.11] — 2026-01-22\n\n### Fixed\n\n- Saved queues\n\n---\n\n"
            "## [v0.0.10] — 2026-01-21\n\nOlder release\n"
        )
        self.assertEqual(changes_for_version(text, "0.0.11"), "### Fixed\n\n- Saved queues")
        self.assertEqual(changes_for_version(text, "0.0.10"), "Older release")
        for invalid in (text * 2, "## [v0.0.11]\n---\n", "## [Unreleased]\nPending"):
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                changes_for_version(invalid, "0.0.11")

    def test_release_notes_cover_the_current_workspace_version(self):
        root = RELEASE_DIR.parents[1]
        with (root / "Cargo.toml").open("rb") as manifest:
            version = tomllib.load(manifest)["workspace"]["package"]["version"]
        self.assertTrue(changes_for_version((root / "CHANGELOG.md").read_text(encoding="utf-8"), version))
        workflow = (root / ".github/workflows/release-build.yml").read_text(encoding="utf-8")
        self.assertIn('scripts/release/release_notes.py "$IRIS_VERSION"', workflow)
        self.assertEqual(workflow.count('--notes-file "$NOTES"'), 2)

    def test_build_latest_manifest_filters_binaries_and_verifies_sha256_on_disk(self):
        import importlib.util
        script_path = Path(__file__).resolve().parents[1] / "scripts/release/build-latest-manifest.py"
        spec = importlib.util.spec_from_file_location("latest_manifest", script_path)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            assets_dir = root / "assets"
            assets_dir.mkdir()
            mac_arm_dmg = assets_dir / "Iris-0.0.7-macos-arm64.dmg"
            mac_arm_zip = assets_dir / "Iris-0.0.7-macos-arm64.zip"
            mac_x64_dmg = assets_dir / "Iris-0.0.7-macos-x86_64.dmg"
            mac_x64_zip = assets_dir / "Iris-0.0.7-macos-x86_64.zip"
            win_setup = assets_dir / "Iris-0.0.7-windows-x86_64-setup.exe"
            src_tar = assets_dir / "Iris-0.0.7-macos-arm64.corresponding-source.tar.gz"
            build_json = assets_dir / "Iris-0.0.7-macos-arm64.zip.build-manifest.json"

            mac_arm_dmg.write_bytes(b"mac-arm-dmg-payload")
            mac_arm_zip.write_bytes(b"mac-arm-zip-payload")
            mac_x64_dmg.write_bytes(b"mac-x64-dmg-payload")
            mac_x64_zip.write_bytes(b"mac-x64-zip-payload")
            win_setup.write_bytes(b"MZ-setup-payload")
            src_tar.write_bytes(b"lgpl-source")
            build_json.write_bytes(b"{}")

            # SHA256SUMS.txt lives outside assets_dir (matching publish job staging).
            sums_file = root / "SHA256SUMS.txt"
            sums_lines = []
            for p in (mac_arm_dmg, mac_arm_zip, mac_x64_dmg, mac_x64_zip, win_setup, src_tar, build_json):
                digest = hashlib.sha256(p.read_bytes()).hexdigest()
                sums_lines.append(f"{digest}  {p.name}\n")
            sums_file.write_text("".join(sums_lines), encoding="utf-8")

            doc = mod.build_latest_manifest(
                assets_dir=assets_dir,
                sums_file=sums_file,
                repo="Alpenl/iris",
                version="0.0.7",
                notes="Auto-update test",
            )
            self.assertEqual(doc["schema"], 1)
            self.assertEqual(doc["version"], "0.0.7")
            self.assertEqual(doc["tag"], "v0.0.7")
            self.assertEqual(
                [a["name"] for a in doc["assets"]],
                [
                    "Iris-0.0.7-macos-arm64.dmg",
                    "Iris-0.0.7-macos-arm64.zip",
                    "Iris-0.0.7-macos-x86_64.dmg",
                    "Iris-0.0.7-macos-x86_64.zip",
                    "Iris-0.0.7-windows-x86_64-setup.exe",
                ],
            )
            self.assertEqual(doc["assets"][1]["size"], len(b"mac-arm-zip-payload"))

            # Tampering an on-disk binary after SHA256SUMS generation must raise ValueError.
            mac_arm_zip.write_bytes(b"tampered")
            with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
                mod.build_latest_manifest(
                    assets_dir=assets_dir,
                    sums_file=sums_file,
                    repo="Alpenl/iris",
                    version="0.0.7",
                )

    def test_build_latest_manifest_rejects_path_like_asset_and_delta_names(self):
        import importlib.util

        script_path = Path(__file__).resolve().parents[1] / "scripts/release/build-latest-manifest.py"
        spec = importlib.util.spec_from_file_location("latest_manifest_paths", script_path)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            archive = root / "Iris-0.0.7-macos-arm64.zip"
            archive.write_bytes(b"payload")
            digest = hashlib.sha256(archive.read_bytes()).hexdigest()
            sums = root / "SHA256SUMS.txt"

            for bad_name in (
                "Iris-0.0.7-macos-arm64/../../outside.zip",
                r"Iris-0.0.7-macos-arm64\\outside.zip",
                "../Iris-0.0.7-macos-arm64.zip",
                "/tmp/Iris-0.0.7-macos-arm64.zip",
            ):
                sums.write_text(f"{digest}  {bad_name}\n", encoding="utf-8")
                with self.subTest(kind="checksum", bad_name=bad_name), self.assertRaisesRegex(
                    ValueError, "Unsafe release asset filename"
                ):
                    mod.build_latest_manifest(
                        assets_dir=root,
                        sums_file=sums,
                        repo="Alpenl/iris",
                        version="0.0.7",
                    )

            sums.write_text(f"{digest}  {archive.name}\n", encoding="utf-8")
            delta_base = {
                "from_version": "0.0.6",
                "platform": "macos-arm64",
                "target_kind": "mac_app_zip",
                "sha256": digest,
                "size": archive.stat().st_size,
                "target_tree_sha256": "a" * 64,
            }
            for bad_name in (
                "Iris-0.0.6-to-0.0.7-macos-arm64/../../outside.delta.zip",
                r"Iris-0.0.6-to-0.0.7-macos-arm64\\outside.delta.zip",
                "../Iris-0.0.6-to-0.0.7-macos-arm64.delta.zip",
                "/tmp/Iris-0.0.6-to-0.0.7-macos-arm64.delta.zip",
            ):
                item = {**delta_base, "name": bad_name}
                with self.subTest(kind="delta", bad_name=bad_name), self.assertRaisesRegex(
                    ValueError, "Invalid or duplicate delta filename"
                ):
                    mod.build_latest_manifest(
                        assets_dir=root,
                        sums_file=sums,
                        repo="Alpenl/iris",
                        version="0.0.7",
                        deltas=[item],
                    )

    def test_build_latest_manifest_rejects_mismatched_versions_duplicate_sums_and_bad_repo(self):
        import importlib.util

        script_path = Path(__file__).resolve().parents[1] / "scripts/release/build-latest-manifest.py"
        spec = importlib.util.spec_from_file_location("latest_manifest_validation", script_path)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            archive = root / "Iris-0.0.8-macos-arm64.zip"
            archive.write_bytes(b"payload")
            digest = hashlib.sha256(archive.read_bytes()).hexdigest()
            sums = root / "SHA256SUMS.txt"
            sums.write_text(f"{digest}  {archive.name}\n", encoding="utf-8")

            with self.assertRaisesRegex(ValueError, "does not match version"):
                mod.build_latest_manifest(root, sums, "Alpenl/iris", "0.0.7")

            sums.write_text(
                f"{digest}  Iris-0.0.8-macos-arm64.zip\n"
                f"{digest}  Iris-0.0.8-macos-arm64.zip\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(ValueError, "Duplicate SHA256SUMS entry"):
                mod.build_latest_manifest(root, sums, "Alpenl/iris", "0.0.8")

            sums.write_text(f"{digest}  {archive.name}\n", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "Invalid GitHub repository slug"):
                mod.build_latest_manifest(root, sums, "Alpenl/iris?x=1", "0.0.8")

            sums.write_text(f"{digest}  Iris-0.0.8-macos-arm64?.zip\n", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "Unsafe release asset filename"):
                mod.build_latest_manifest(root, sums, "Alpenl/iris", "0.0.8")

    def test_build_latest_manifest_rejects_malformed_checksum_rows(self):
        import importlib.util

        script_path = Path(__file__).resolve().parents[1] / "scripts/release/build-latest-manifest.py"
        spec = importlib.util.spec_from_file_location("latest_manifest_checksum_rows", script_path)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            archive = root / "Iris-0.0.8-macos-arm64.zip"
            archive.write_bytes(b"payload")
            digest = hashlib.sha256(archive.read_bytes()).hexdigest()
            sums = root / "SHA256SUMS.txt"
            sums.write_text(
                f"{digest}  {archive.name}\ntruncated-entry\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(ValueError, "Malformed SHA256SUMS entry"):
                mod.build_latest_manifest(root, sums, "Alpenl/iris", "0.0.8")

    def test_release_packaging_uses_clean_names_and_omits_redundant_license_tarball(self):
        pkg_src = (RELEASE_DIR / "package.py").read_text(encoding="utf-8")
        self.assertIn('artifact = f"Iris-{args.version}-{manifest[\'target\']}"', pkg_src)
        self.assertNotIn("{args.mode}", pkg_src)
        self.assertNotIn(".licenses.tar.gz", pkg_src)
        workflow = (RELEASE_DIR.parents[1] / ".github/workflows/release-build.yml").read_text(encoding="utf-8")
        self.assertNotIn("-${IRIS_MODE}", workflow)
        self.assertIn('--sums-file "$SUMS"', workflow)

    def test_release_publishes_corresponding_source_archives(self):
        root = RELEASE_DIR.parents[1]
        workflow = (root / ".github/workflows/release-build.yml").read_text(encoding="utf-8")
        expected_sources = {
            f"Iris-${{IRIS_VERSION}}-{target}.{kind}corresponding-source.tar.gz"
            for target in ("macos-arm64", "macos-x86_64", "windows-x86_64")
            for kind in ("", "rust-", "iris-")
        }
        expected_binaries = {
            "Iris-${IRIS_VERSION}-macos-arm64.dmg",
            "Iris-${IRIS_VERSION}-macos-arm64.zip",
            "Iris-${IRIS_VERSION}-macos-x86_64.dmg",
            "Iris-${IRIS_VERSION}-macos-x86_64.zip",
            "Iris-${IRIS_VERSION}-windows-x86_64-setup.exe",
            "Iris-${IRIS_VERSION}-windows-x86_64.zip",
        }
        for array, expected in (("EXPECTED_SOURCES", expected_sources), ("EXPECTED_BINARIES", expected_binaries)):
            with self.subTest(array=array):
                match = re.search(rf"\b{array}=\(\s*\n(.*?)^\s*\)", workflow, re.MULTILINE | re.DOTALL)
                self.assertIsNotNone(match)
                entries = re.findall(r'^\s*"([^"\n]+)"\s*$', match.group(1), re.MULTILINE)
                self.assertEqual(set(entries), expected)
                self.assertEqual(len(entries), len(expected))
        self.assertIn('for name in "${EXPECTED_BINARIES[@]}" "${EXPECTED_SOURCES[@]}"; do', workflow)
        pkg_src = (RELEASE_DIR / "package.py").read_text(encoding="utf-8")
        self.assertIn("from the same GitHub Release", pkg_src)
        self.assertNotIn("archived in CI", pkg_src)
        self.assertNotIn("CI build artifacts", (root / "README.md").read_text(encoding="utf-8"))
        for name in ("README.zh-CN.md", "docs/DECISIONS.md"):
            self.assertNotIn("CI 构建产物", (root / name).read_text(encoding="utf-8"))


def _openssl_with_ed25519_rawin():
    candidates = [
        os.environ.get("IRIS_TEST_OPENSSL"), shutil.which("openssl"),
        "/opt/homebrew/opt/openssl/bin/openssl", "/opt/homebrew/opt/openssl@3/bin/openssl",
        "/usr/local/opt/openssl/bin/openssl", "/usr/local/opt/openssl@3/bin/openssl",
    ]
    for candidate in candidates:
        if not candidate or not Path(candidate).is_file():
            continue
        algorithms = subprocess.run([candidate, "list", "-public-key-algorithms"], capture_output=True,
                                    text=True, encoding="utf-8", errors="replace", timeout=10)
        if algorithms.returncode or not re.search(r"\bED25519\b", algorithms.stdout, re.IGNORECASE):
            continue
        help_text = subprocess.run([candidate, "pkeyutl", "-help"], capture_output=True,
                                   text=True, encoding="utf-8", errors="replace", timeout=10)
        if not help_text.returncode and "-rawin" in (help_text.stdout + "\n" + help_text.stderr).split():
            return candidate
    return None


class SignLatestManifestScriptTests(unittest.TestCase):
    @staticmethod
    def _load():
        script_path = Path(__file__).resolve().parents[1] / "scripts/release/sign-latest-manifest.py"
        spec = spec_from_file_location("sign_latest_manifest", script_path)
        mod = module_from_spec(spec)
        spec.loader.exec_module(mod)
        return mod

    def test_signature_context_matches_rust_client(self):
        mod = self._load()
        rust = (Path(__file__).resolve().parents[1] / "crates/iris-updater/src/signature.rs").read_text(encoding="utf-8")
        match = re.search(r'MANIFEST_SIGNATURE_CONTEXT: &\[u8\] = b"([^"]*)";', rust)
        self.assertIsNotNone(match)
        self.assertEqual(match.group(1).replace("\\0", "\0").encode(), mod.MANIFEST_SIGNATURE_CONTEXT)
        keys = mod.parse_public_keys(mod.DEFAULT_PUBLIC_KEYS.read_text(encoding="utf-8"))
        self.assertGreaterEqual(len(keys), 1)

    def test_missing_or_half_configured_keys(self):
        mod = self._load()
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory)
            manifest = tmp / "latest.json"
            manifest.write_text("{}", encoding="utf-8")
            empty_pub = tmp / "empty.pub"
            empty_pub.write_text("# no keys yet\n", encoding="utf-8")
            some_pub = tmp / "some.pub"
            some_pub.write_text(base64.b64encode(bytes(32)).decode() + "\n", encoding="utf-8")
            base = ["--manifest", str(manifest), "--key-env", "IRIS_TEST_NO_SUCH_KEY"]
            with patch.dict(os.environ, {}, clear=False), contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                os.environ.pop("IRIS_TEST_NO_SUCH_KEY", None)
                self.assertEqual(mod.main([*base, "--public-keys", str(empty_pub)]), 0)
                self.assertFalse((tmp / "latest.json.sig").exists())
                self.assertEqual(mod.main([*base, "--public-keys", str(some_pub)]), 1)
                os.environ["IRIS_TEST_NO_SUCH_KEY"] = "-----BEGIN PRIVATE KEY-----"
                self.assertEqual(mod.main([*base, "--public-keys", str(empty_pub)]), 1)
            with self.assertRaises(ValueError):
                mod.parse_public_keys(base64.b64encode(bytes(31)).decode())

    def test_manifest_fixture_requires_ed25519_and_raw_input(self):
        for algorithms, options, expected in (
            ("ED25519", "-rawin", True), ("RSA", "-rawin", False),
            ("ED25519", "-rawin-extra", False), ("ED25519", "-in", False),
        ):
            def probe(cmd, **kwargs):
                data = {"version": "OpenSSL 4.1", "list": algorithms, "pkeyutl": options}
                return subprocess.CompletedProcess(cmd, 0, data[cmd[1]], "")

            with (self.subTest(algorithms=algorithms, options=options),
                  patch.dict(os.environ, {"IRIS_TEST_OPENSSL": sys.executable}),
                  patch.object(subprocess, "run", side_effect=probe)):
                self.assertEqual(_openssl_with_ed25519_rawin() is not None, expected)

    def test_signs_and_rejects_key_not_listed(self):
        openssl = _openssl_with_ed25519_rawin()
        if openssl is None:
            self.skipTest("OpenSSL with Ed25519 and pkeyutl -rawin not available")
        mod = self._load()
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory)

            def keypair(name):
                pem = tmp / f"{name}.pem"
                subprocess.run([openssl, "genpkey", "-algorithm", "ed25519", "-out", str(pem)], check=True, capture_output=True)
                der = subprocess.run([openssl, "pkey", "-in", str(pem), "-pubout", "-outform", "DER"], check=True, capture_output=True).stdout
                return pem.read_text(encoding="utf-8"), der[-32:]

            good_pem, good_pub = keypair("good")
            other_pem, _ = keypair("other")
            manifest = tmp / "latest.json"
            manifest.write_bytes(b'{"schema":1}')
            sig = mod.sign_manifest(manifest, good_pem, [good_pub], openssl)
            self.assertEqual(len(base64.b64decode(sig.strip())), 64)
            with self.assertRaisesRegex(RuntimeError, "does not match"):
                mod.sign_manifest(manifest, other_pem, [good_pub], openssl)


class DeltaUpdateScriptTests(unittest.TestCase):
    @staticmethod
    def _load(name: str):
        script_path = RELEASE_DIR / name
        spec = spec_from_file_location(name.replace("-", "_").replace(".py", ""), script_path)
        mod = module_from_spec(spec)
        spec.loader.exec_module(mod)
        return mod

    def test_build_delta_archive_roundtrip_self_verifies_and_integrates_with_latest_manifest(self):
        delta_mod = self._load("build-delta.py")
        manifest_mod = self._load("build-latest-manifest.py")

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old_zip = root / "Iris-0.0.17-windows-x86_64.zip"
            new_zip = root / "Iris-0.0.18-windows-x86_64.zip"
            delta_zip = root / "Iris-0.0.17-to-0.0.18-windows-x86_64.delta.zip"

            import random
            rng = random.Random(42)
            unchanged_dll = rng.randbytes(128 * 1024)
            old_exe = b"MZ\x90\x00" + rng.randbytes(96 * 1024)
            new_exe_buf = bytearray(old_exe)
            new_exe_buf[128:136] = b"\xAA\xBB\xCC\xDD\xEE\xFF\x11\x22"
            new_exe_buf[4096:4100] = b"\x01\x02\x03\x04"
            new_exe = bytes(new_exe_buf) + b"-v0.0.18-suffix"

            with zipfile.ZipFile(old_zip, "w", zipfile.ZIP_DEFLATED) as zf:
                zf.writestr("Iris/iris.exe", old_exe)
                zf.writestr("Iris/libmpv-2.dll", unchanged_dll)
                zf.writestr("Iris/obsolete.dll", b"old-removed-dll")
                zf.writestr("Iris/compliance/notice.txt", b"v0.0.17")

            with zipfile.ZipFile(new_zip, "w", zipfile.ZIP_DEFLATED) as zf:
                zf.writestr("Iris/iris.exe", new_exe)
                zf.writestr("Iris/libmpv-2.dll", unchanged_dll)
                zf.writestr("Iris/compliance/notice.txt", b"v0.0.18")

            meta = delta_mod.build_delta_archive(
                old_zip,
                new_zip,
                delta_zip,
                "0.0.17",
                "0.0.18",
                "windows-x86_64",
                inno_compatible=True,
            )
            self.assertIsNotNone(meta)
            self.assertTrue(delta_zip.is_file())
            self.assertLess(meta["size"], new_zip.stat().st_size // 4)
            self.assertTrue(meta["inno_compatible"])
            self.assertEqual(meta["target_kind"], "windows_dir")

            with zipfile.ZipFile(delta_zip, "r") as zf:
                dm = json.loads(zf.read("delta-manifest.json").decode("utf-8"))
                ops = {e["path"]: e["op"] for e in dm["entries"]}
                self.assertEqual(ops["libmpv-2.dll"], "copy")
                self.assertEqual(ops["iris.exe"], "patch")
                self.assertEqual(ops["compliance/notice.txt"], "replace")
                self.assertEqual(dm["deleted"], ["obsolete.dll"])

            sums_file = root / "SHA256SUMS.txt"
            sums_file.write_text(
                f"{hashlib.sha256(new_zip.read_bytes()).hexdigest()}  {new_zip.name}\n"
                f"{meta['sha256']}  {delta_zip.name}\n",
                encoding="utf-8",
            )
            doc = manifest_mod.build_latest_manifest(
                assets_dir=root,
                sums_file=sums_file,
                repo="Alpenl/iris",
                version="0.0.18",
                deltas=[meta],
            )
            self.assertEqual(doc["schema"], 1)
            self.assertEqual([a["name"] for a in doc["assets"]], [new_zip.name])
            self.assertEqual(len(doc["deltas"]), 1)
            self.assertEqual(doc["deltas"][0]["name"], delta_zip.name)
            self.assertEqual(doc["deltas"][0]["target_tree_sha256"], meta["target_tree_sha256"])

            # Tampering delta file on disk must fail closed in build_latest_manifest.
            delta_zip.write_bytes(b"corrupted-delta")
            with self.assertRaisesRegex(ValueError, "Delta SHA-256 mismatch"):
                manifest_mod.build_latest_manifest(
                    assets_dir=root,
                    sums_file=sums_file,
                    repo="Alpenl/iris",
                    version="0.0.18",
                    deltas=[meta],
                )

    def test_build_delta_rejects_duplicate_or_case_colliding_zip_paths(self):
        delta_mod = self._load("build-delta.py")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            archive = root / "Iris-0.0.1-windows-x86_64.zip"
            with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as zf:
                zf.writestr("Iris/iris.exe", b"one")
                zf.writestr("Iris/IRIS.exe", b"two")
            with self.assertRaisesRegex(ValueError, "Duplicate or case-colliding ZIP path"):
                delta_mod._read_zip_tree(archive, "Iris")

    def test_build_delta_rejects_entries_outside_root_dir_and_protects_all_uninstallers(self):
        delta_mod = self._load("build-delta.py")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for label, extra_name in (
                ("top-level-file", "stray.txt"),
                ("other-root-file", "Other/extra.dll"),
                ("other-root-dir", "Other/"),
                ("windows-macosx-metadata", "__MACOSX/Iris/._iris.exe"),
            ):
                archive = root / f"{label}.zip"
                with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as zf:
                    zf.writestr("Iris/iris.exe", b"MZ")
                    zf.writestr(extra_name, b"" if extra_name.endswith("/") else b"stray")
                with self.subTest(label=label), self.assertRaisesRegex(ValueError, "outside"):
                    delta_mod._read_zip_tree(archive, "Iris")

            # Normal control: macOS ditto ZIP may carry __MACOSX/ metadata alongside Iris.app/.
            mac_zip = root / "Iris-0.0.1-macos-arm64.zip"
            with zipfile.ZipFile(mac_zip, "w", zipfile.ZIP_DEFLATED) as zf:
                zf.writestr("Iris.app/Contents/MacOS/iris", b"macho")
                zf.writestr("__MACOSX/Iris.app/Contents/MacOS/._iris", b"appledouble")
            tree = delta_mod._read_zip_tree(mac_zip, "Iris.app")
            self.assertEqual(set(tree), {"Contents/MacOS/iris"})

            # Uninstaller protection covers unins[0-9]{3}.(exe|dat|msg) consistently.
            old_zip = root / "old.zip"
            new_zip_bad = root / "new-bad.zip"
            new_zip_ok = root / "new-ok.zip"
            with zipfile.ZipFile(old_zip, "w", zipfile.ZIP_DEFLATED) as zf:
                zf.writestr("Iris/iris.exe", b"MZ" + b"a" * 4096)
                zf.writestr("Iris/unins000.msg", b"msg")
                zf.writestr("Iris/unins002.exe", b"unins")
            with zipfile.ZipFile(new_zip_bad, "w", zipfile.ZIP_DEFLATED) as zf:
                zf.writestr("Iris/iris.exe", b"MZ" + b"a" * 4096)
                zf.writestr("Iris/unins000.msg", b"msg")
            with self.assertRaisesRegex(ValueError, "reserved uninstaller"):
                delta_mod.build_delta_archive(
                    old_zip, new_zip_bad, root / "bad.delta.zip", "0.0.1", "0.0.2", "windows-x86_64"
                )
            with zipfile.ZipFile(new_zip_ok, "w", zipfile.ZIP_DEFLATED) as zf:
                zf.writestr("Iris/iris.exe", b"MZ" + b"a" * 4096)
            out_delta = root / "ok.delta.zip"
            delta_mod.build_delta_archive(
                old_zip, new_zip_ok, out_delta, "0.0.1", "0.0.2", "windows-x86_64", max_ratio=10.0
            )
            with zipfile.ZipFile(out_delta, "r") as zf:
                dm = json.loads(zf.read("delta-manifest.json").decode("utf-8"))
                self.assertEqual(dm["deleted"], [])

    def test_generate_release_deltas_fails_closed_and_paginates_releases(self):
        delta_mod = self._load("build-delta.py")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            assets_dir = root / "assets"
            assets_dir.mkdir()
            sums_file = root / "SHA256SUMS.txt"
            sums_file.write_text("", encoding="utf-8")
            output_meta = root / "deltas.json"
            pub_keys = root / "keys.pub"
            pub_keys.write_text(base64.b64encode(b"\x01" * 32).decode("ascii") + "\n", encoding="utf-8")
            empty_keys = root / "empty.pub"
            empty_keys.write_text("# comment only\n", encoding="utf-8")

            # 1. Missing public keys must fail closed (never exit 0 with []).
            with self.assertRaisesRegex(RuntimeError, "public key"):
                delta_mod.generate_release_deltas(
                    "Alpenl/iris", "0.0.20", assets_dir, sums_file, output_meta, empty_keys
                )

            # 2. GitHub API query failure must fail closed.
            with patch.object(delta_mod, "_gh_json", side_effect=RuntimeError("api down")):
                with self.assertRaisesRegex(RuntimeError, "api down"):
                    delta_mod.generate_release_deltas(
                        "Alpenl/iris", "0.0.20", assets_dir, sums_file, output_meta, pub_keys
                    )

            # 3. Truncated release listing (>1000 entries) must fail closed.
            full_page = [{"tag_name": f"media-sdk-v{i}", "draft": False, "prerelease": True} for i in range(100)]
            with patch.object(delta_mod, "_gh_json", return_value=full_page):
                with self.assertRaisesRegex(RuntimeError, "truncated"):
                    delta_mod.generate_release_deltas(
                        "Alpenl/iris", "0.0.20", assets_dir, sums_file, output_meta, pub_keys
                    )

            # 4. No prior stable release with retain_base set must fail closed; without retain_base returns [].
            with patch.object(delta_mod, "_gh_json", return_value=[]):
                with self.assertRaisesRegex(RuntimeError, "prior stable release"):
                    delta_mod.generate_release_deltas(
                        "Alpenl/iris", "0.0.20", assets_dir, sums_file, output_meta, pub_keys,
                        retain_base=root / "base",
                    )
                self.assertEqual(
                    delta_mod.generate_release_deltas(
                        "Alpenl/iris", "0.0.20", assets_dir, sums_file, output_meta, pub_keys
                    ),
                    [],
                )

            # 5. Pagination reaches page 2 past 100 prereleases, and signature failure fails closed.
            page2 = [{"tag_name": "v0.0.19", "draft": False, "prerelease": False}]
            seen_urls = []

            def fake_gh_json(args):
                seen_urls.append(args[-1])
                if args[-1].endswith("page=1"):
                    return full_page
                if args[-1].endswith("page=2"):
                    return page2
                raise AssertionError(f"unexpected gh api call: {args}")

            def fake_dl_manifest(cmd, **_kwargs):
                out_dir = Path(cmd[cmd.index("-D") + 1])
                (out_dir / "latest.json").write_text('{"version":"0.0.19","tag":"v0.0.19","assets":[]}', encoding="utf-8")
                (out_dir / "latest.json.sig").write_bytes(b"\x00" * 64)
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

            fake_sign = unittest.mock.MagicMock()
            fake_sign.parse_public_keys.return_value = [b"\x00" * 32]
            fake_sign.verify_manifest_signature.return_value = False

            with patch.object(delta_mod, "_gh_json", side_effect=fake_gh_json), \
                 patch.object(delta_mod, "_load_sign_module", return_value=fake_sign), \
                 patch.object(delta_mod.subprocess, "run", side_effect=fake_dl_manifest):
                with self.assertRaisesRegex(RuntimeError, "signature verification failed"):
                    delta_mod.generate_release_deltas(
                        "Alpenl/iris", "0.0.20", assets_dir, sums_file, output_meta, pub_keys,
                        retain_base=root / "base-sig",
                    )
            self.assertEqual(
                seen_urls,
                [
                    "repos/Alpenl/iris/releases?per_page=100&page=1",
                    "repos/Alpenl/iris/releases?per_page=100&page=2",
                ],
            )
            self.assertFalse((root / "base-sig").exists())

            # 6. Failed download of prior latest.json / latest.json.sig must fail closed.
            with patch.object(delta_mod, "_gh_json", return_value=page2), \
                 patch.object(delta_mod, "_load_sign_module", return_value=fake_sign), \
                 patch.object(
                     delta_mod.subprocess,
                     "run",
                     return_value=subprocess.CompletedProcess([], 1, stdout="", stderr="not found"),
                 ):
                with self.assertRaisesRegex(RuntimeError, "latest.json"):
                    delta_mod.generate_release_deltas(
                        "Alpenl/iris", "0.0.20", assets_dir, sums_file, output_meta, pub_keys
                    )

    def test_check_inno_script_unchanged_normalizes_crlf_and_detects_real_edits(self):
        delta_mod = self._load("build-delta.py")
        local_bytes = (RELEASE_DIR / "windows-installer.iss").read_bytes()
        lf_bytes = local_bytes.replace(b"\r\n", b"\n")
        encoded_lf = base64.b64encode(lf_bytes).decode("ascii")
        encoded_modified = base64.b64encode(lf_bytes + b"\n; changed\n").decode("ascii")

        with unittest.mock.patch.object(
            delta_mod,
            "_gh_json",
            return_value={"encoding": "base64", "content": encoded_lf},
        ):
            self.assertTrue(delta_mod._check_inno_script_unchanged("Alpenl/iris", "v0.0.18"))

        with unittest.mock.patch.object(
            delta_mod,
            "_gh_json",
            return_value={"encoding": "base64", "content": encoded_modified},
        ):
            self.assertFalse(delta_mod._check_inno_script_unchanged("Alpenl/iris", "v0.0.18"))

    def test_create_macos_dmg_copies_app_into_layout_template(self):
        pkg_mod = self._load("package.py")
        template = pkg_mod.ROOT / "Resources/dmg/template.dmg"
        self.assertEqual(template.read_bytes()[-512:-508], b"koly", "template must be a UDIF image")
        with tempfile.TemporaryDirectory() as directory:
            app, dmg = Path(directory) / "Iris.app", Path(directory) / "Iris.dmg"
            commands = []
            pkg_mod.create_macos_dmg(app, dmg, runner=commands.append)
            self.assertEqual([cmd[:2] for cmd in commands], [
                ["hdiutil", "convert"], ["hdiutil", "attach"], ["ditto", app],
                ["hdiutil", "detach"], ["hdiutil", "convert"],
            ])
            self.assertEqual(commands[0][2], template)
            mount = commands[3][-1]
            self.assertEqual(commands[2][-1], mount / "Iris.app")
            self.assertEqual(commands[-1][-1], dmg)
            self.assertFalse(mount.parent.exists(), "work directory must be removed")

    def test_create_macos_dmg_retries_resource_busy_and_fails_fast_on_other_errors(self):
        pkg_mod = self._load("package.py")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            app, dmg = root / "Iris.app", root / "Iris-0.0.19-macos-x86_64.dmg"

            def attempt(step, message, failures):
                """Fail `step` with `message` for the first `failures` attempts."""
                calls, sleeps = [], []

                def runner(cmd):
                    # The template conversion comes first, so tell the two apart by their output.
                    name = "publish" if cmd[-1] == dmg else cmd[1]
                    if name != step:
                        return
                    calls.append(cmd)
                    self.assertFalse(dmg.exists(), "partial DMG must be removed before retry")
                    dmg.write_bytes(b"partial")
                    if len(calls) <= failures:
                        raise subprocess.CalledProcessError(1, cmd, output=message)
                    dmg.write_bytes(b"valid-dmg")

                error = None
                with contextlib.redirect_stderr(io.StringIO()) as retries:
                    try:
                        pkg_mod.create_macos_dmg(app, dmg, runner=runner, sleeper=sleeps.append)
                    except subprocess.CalledProcessError as raised:
                        error = raised
                self.assertEqual(len(retries.getvalue().splitlines()), len(sleeps))
                result = dmg.read_bytes()
                dmg.unlink()
                return len(calls), sleeps, error, result

            busy = "hdiutil: failed - Resource busy\n"
            for step in ("convert", "detach", "publish"):
                with self.subTest(step):
                    calls, sleeps, error, result = attempt(step, busy, 2)
                    self.assertEqual((calls, sleeps, error), (3, [2.0, 5.0], None))
                    self.assertEqual(result, b"valid-dmg")

            calls, sleeps, error, _ = attempt("publish", "hdiutil: failed - No space left on device\n", 1)
            self.assertEqual((calls, sleeps), (1, []))
            self.assertIsNotNone(error)

            calls, sleeps, error, _ = attempt("publish", busy, 99)
            self.assertEqual(calls, len(pkg_mod.DMG_CREATE_RETRY_DELAYS) + 1)
            self.assertEqual(sleeps, list(pkg_mod.DMG_CREATE_RETRY_DELAYS))
            self.assertIsNotNone(error)


class ReleaseGateScriptTests(unittest.TestCase):
    SHA = "a1b88dc4f79d8840ee41cf89da74800abd6b4017"
    REPO = "Alpenl/iris"

    def setUp(self):
        spec = spec_from_file_location("release_gate", RELEASE_DIR / "check-release-gate.py")
        self.mod = module_from_spec(spec)
        spec.loader.exec_module(self.mod)

    def test_candidate_jobs_cannot_approve_or_publish(self):
        workflows = RELEASE_DIR.parents[1] / ".github/workflows"
        for filename, environment in [("release-build", "iris-release"),
                                      ("media-sdk-release", "media-sdk-release"),
                                      ("plugin-sdk-publish", "crates-io")]:
            with self.subTest(workflow=filename):
                workflow = (workflows / (filename + ".yml")).read_text(encoding="utf-8")
                inputs = workflow.split("permissions:", 1)[0]
                self.assertIn("publish_release:", inputs)
                self.assertIn("default: false", inputs.split("publish_release:", 1)[1])
                before, publish = workflow.split("\n  publish:\n", 1)
                self.assertNotIn(": write", before)
                self.assertNotIn("environment:", before)
                self.assertIn("check-release-gate.py candidate", before)
                self.assertIn("github.event_name == 'workflow_dispatch' && inputs.publish_release", publish)
                self.assertIn(f"environment: {environment}", publish)
                self.assertIn("actions: read", publish)
                self.assertIn(f"check-release-gate.py approval --environment {environment}", publish)
                self.assertIn("needs.candidate.outputs.digest", publish)
                candidate = before.split("\n  candidate:\n", 1)[1]
                self.assertNotIn("overwrite: true", candidate)
                artifact = re.search(r"name: ([\w-]+-candidate-\$\{\{ github.run_attempt \}\})", candidate)
                self.assertIsNotNone(artifact)
                self.assertIn(artifact[0], publish)
                self.assertNotIn("--clobber", workflow)
                if filename == "plugin-sdk-publish":
                    self.assertNotIn("id-token:", before)
                    self.assertNotIn("crates-io-auth-action", before)
                    self.assertLess(publish.index("check-release-gate.py approval"), publish.index("crates-io-auth-action"))
                elif filename == "media-sdk-release":
                    self.assertNotIn("gh release edit", workflow)
                    self.assertNotIn("gh release upload", workflow)
                    self.assertIn("--verify-tag", publish)
                    self.assertLess(publish.index("check-release-gate.py approval"), publish.index("gh release create"))

    def test_publication_requires_this_runs_review_and_exact_candidate(self):
        env = dict(GITHUB_REPOSITORY=self.REPO, GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_SHA=self.SHA,
                   GITHUB_RUN_ID="183", GITHUB_RUN_ATTEMPT="1", GITHUB_ACTOR="author", GITHUB_ACTOR_ID="10",
                   GITHUB_WORKFLOW_REF=f"{self.REPO}/.github/workflows/release-build.yml@refs/tags/v0.0.43",
                   GITHUB_WORKFLOW_SHA=self.SHA,
                   GITHUB_REF="refs/tags/v0.0.43")
        user = dict(type="User", id=20, login="reviewer")
        approval = dict(state="approved", environments=[{"name": "iris-release"}], user=user)
        with tempfile.TemporaryDirectory() as directory, contextlib.redirect_stderr(io.StringIO()):
            file = Path(directory) / "asset"
            file.write_bytes(b"verified archive")

            def candidate(source):
                out = io.StringIO()
                with patch.dict(os.environ, source, clear=True), contextlib.redirect_stdout(out):
                    self.assertEqual(self.mod.main(["candidate", directory]), 0)
                digest = out.getvalue().strip().removeprefix("digest=")
                self.assertRegex(digest, "^[a-f0-9]{64}$")
                return digest

            reviewed = candidate(env)

            def run(reviews, *, sha=self.SHA, digest=reviewed, **changes):
                paths = []
                def fetch(path):
                    paths.append(path)
                    return {f"repos/{self.REPO}/actions/runs/183/approvals": reviews,
                            f"repos/{self.REPO}/git/ref/tags/v0.0.43": {
                                "ref": env["GITHUB_REF"], "object": {"type": "commit", "sha": sha}}}[path]
                with patch.dict(os.environ, dict(env, **changes), clear=True), contextlib.redirect_stdout(io.StringIO()):
                    result = self.mod.main(["approval", "--tag", "v0.0.43", "--environment", "iris-release",
                                            "--digest", digest, directory], fetch=fetch)
                return result, len(paths)

            self.assertEqual(run([approval]), (0, 2))
            # A trial, a different run and the unsigned local inventory can all
            # contain byte-identical files. None is the candidate approved here.
            for other in ({}, dict(env, GITHUB_EVENT_NAME="push"), dict(env, GITHUB_RUN_ID="182"),
                          dict(env, GITHUB_RUN_ATTEMPT="2"), dict(env, GITHUB_SHA="b" * 40),
                          dict(env, GITHUB_WORKFLOW_SHA="f" * 40), dict(env, GITHUB_REF="refs/tags/v0.0.42")):
                with self.subTest(source=other):
                    self.assertEqual(run([approval], digest=candidate(other)), (1, 0))
            for reviews in ([], {}, [approval, approval], [dict(approval, state="rejected")],
                            [dict(approval, environments=[{"name": "crates-io"}])],
                            [dict(approval, user=dict(user, type="Bot"))], [dict(approval, user=dict(user, id=10))],
                            [dict(approval, user=dict(user, login="AUTHOR"))]):
                with self.subTest(reviews=reviews):
                    self.assertEqual(run(reviews), (1, 1))
            for changes in ({"GITHUB_REF": "refs/heads/codex/iris-next"}, {"GITHUB_REPOSITORY": "other/iris"},
                            {"GITHUB_WORKFLOW_SHA": "0" * 40},
                            {"GITHUB_WORKFLOW_REF": env["GITHUB_WORKFLOW_REF"].replace("release-build", "check")},
                            {"GITHUB_WORKFLOW_REF": env["GITHUB_WORKFLOW_REF"].replace("v0.0.43", "v0.0.42")},
                            {"GITHUB_EVENT_NAME": "push"}, {"GITHUB_RUN_ATTEMPT": "2"}):
                with self.subTest(changes=changes):
                    # Even a matching digest cannot legitimize a bad dispatch.
                    self.assertEqual(run([approval], digest=candidate(dict(env, **changes)), **changes), (1, 0))
            self.assertEqual(run([approval], sha="0" * 40), (1, 2))
            file.write_bytes(b"changed archive")
            self.assertEqual(run([approval]), (1, 0))
            file.write_bytes(b"verified archive")
            file.rename(file.with_name("other"))
            self.assertEqual(run([approval]), (1, 0))
            file.with_name("other").unlink()
            self.assertEqual(run([approval]), (1, 0))

    def test_plugin_sdk_registry_requires_matching_immutable_packages(self):
        api, sdk = "iris-api", "iris-plugin-sdk"
        expected = {api: "a" * 64, sdk: "b" * 64}
        rows = {name: [dict(name=name, vers="0.0.1", yanked=False, cksum="c" * 64)] for name in expected}

        def pending():
            return plugin_sdk.pending("0.0.9", expected, rows.__getitem__)

        self.assertEqual(pending(), [api, sdk])
        for name in (api, sdk):
            deps = [dict(name=api, req="^0.0.9", kind="normal", optional=False)] if name == sdk else []
            rows[name].append(dict(name=name, vers="0.0.9", yanked=False, cksum=expected[name], deps=deps))
            self.assertEqual(pending(), [sdk] if name == api else [])
        for name in (api, sdk):
            for changes in (dict(yanked=True), dict(cksum="e" * 64), dict(name="another")):
                with self.subTest(name=name, changes=changes), patch.dict(rows[name][-1], changes), self.assertRaises(ValueError):
                    pending()
        rows[api].pop()
        with self.assertRaisesRegex(ValueError, "partial"):
            pending()
        rows[api].clear()
        with self.assertRaisesRegex(ValueError, "Invalid index"):
            pending()

    def test_approval_is_specific_to_the_delivery_workflow_and_tag_family(self):
        for environment, workflow, tag, wrong in (
            ("iris-release", "release-build", "v0.0.67", "plugin-sdk-v0.0.9"),
            ("crates-io", "plugin-sdk-publish", "plugin-sdk-v0.0.9", "v0.0.67"),
            ("media-sdk-release", "media-sdk-release", "media-sdk-v11", "v0.0.67"),
        ):
            for name in (tag, wrong):
                with self.subTest(environment=environment, name=name):
                    ref = f"refs/tags/{name}"
                    env = dict(GITHUB_REPOSITORY=self.REPO, GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_SHA=self.SHA,
                               GITHUB_RUN_ID="183", GITHUB_RUN_ATTEMPT="1", GITHUB_ACTOR="author", GITHUB_ACTOR_ID="10",
                               GITHUB_WORKFLOW_REF=f"{self.REPO}/.github/workflows/{workflow}.yml@{ref}",
                               GITHUB_WORKFLOW_SHA=self.SHA, GITHUB_REF=ref)
                    review = dict(state="approved", environments=[{"name": environment}],
                                  user=dict(type="User", id=20, login="reviewer"))
                    fetch = Mock(side_effect=[[review], {"ref": ref, "object": {"type": "commit", "sha": self.SHA}}])
                    if name == tag:
                        passed, _ = self.mod.independent_approval(environment, name, env, fetch)
                        self.assertTrue(passed)
                    else:
                        with self.assertRaises(ValueError):
                            self.mod.independent_approval(environment, name, env, fetch)
                        fetch.assert_not_called()

    def test_local_and_media_sdk_candidate_digests_remain_offline(self):
        with tempfile.TemporaryDirectory() as directory:
            (Path(directory) / "asset").write_bytes(b"offline")
            expected = hashlib.sha256(json.dumps({"asset": hashlib.sha256(b"offline").hexdigest()}).encode())
            workflow = f"{self.REPO}/.github/workflows/media-sdk-release.yml@refs/heads/codex/iris-next"
            fetch = Mock()
            for env in ({}, {"GITHUB_WORKFLOW_REF": workflow}):
                output = io.StringIO()
                with patch.dict(os.environ, env, clear=True), contextlib.redirect_stdout(output):
                    self.assertEqual(self.mod.main(["candidate", directory], fetch=fetch), 0)
                self.assertEqual(output.getvalue().strip(), f"digest={expected.hexdigest()}")
            fetch.assert_not_called()

    def test_isolated_candidate_cannot_be_replaced_by_a_directory_link(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "other").mkdir()
            (root / "other/asset").write_bytes(b"offline")
            try:
                (root / "candidate").symlink_to(root / "other", target_is_directory=True)
            except OSError as error:
                if getattr(error, "winerror", None) == 1314:
                    self.skipTest("Windows requires permission to create symlinks")
                raise
            with self.assertRaisesRegex(ValueError, "candidate directory"):
                self.mod.candidate_digest(root / "candidate")

    def test_plugin_sdk_consumer_rejects_unused_patch_or_another_registry_version(self):
        api = dict(name="iris-api", version="0.0.9")
        sdk = dict(name="iris-plugin-sdk", version="0.0.9", dependencies=["iris-api"])
        guest = dict(name="iris-consumer", version="0.0.0", dependencies=["iris-plugin-sdk"])
        remote = dict(api, source="registry+https://github.com/rust-lang/crates.io-index", checksum="a" * 64)
        plugin_sdk.verify_consumer([guest, api, sdk], "0.0.9")
        with self.assertRaisesRegex(ValueError, "consumer"):
            plugin_sdk.verify_consumer([api, sdk], "0.0.9")
        for packages in ([remote, sdk], [api, sdk, remote], [api, dict(sdk, dependencies=[])],
                         [dict(api, version="0.0.8"), sdk]):
            with self.assertRaises(ValueError):
                plugin_sdk.verify_consumer([guest, *packages], "0.0.9")
        remote_sdk = dict(sdk, source=remote["source"], checksum="b" * 64)
        expected = {row["name"]: row["checksum"] for row in (remote, remote_sdk)}
        plugin_sdk.verify_consumer([guest, remote, remote_sdk], "0.0.9", expected)
        with self.assertRaisesRegex(ValueError, "consumer"):
            plugin_sdk.verify_consumer([remote, remote_sdk], "0.0.9", expected)
        for changed in (api, dict(remote, checksum="c" * 64), dict(remote, source="other")):
            with self.assertRaises(ValueError):
                plugin_sdk.verify_consumer([guest, changed, remote_sdk], "0.0.9", expected)

    def run_data(self, **changes):
        return dict({"id": 46398733205, "run_attempt": 2, "event": "push",
                     "status": "completed", "conclusion": "success", "head_sha": self.SHA, "head_branch": "main",
                     "path": ".github/workflows/check.yml",
                     "repository": {"full_name": self.REPO},
                     "head_repository": {"full_name": self.REPO},
                     "html_url": "https://github.com/Alpenl/iris/actions/runs/46398733205"}, **changes)

    def jobs_data(self, attempt=2, run_id=46398733205):
        return {"total_count": 5, "jobs": [
            {"name": name, "status": "completed", "conclusion": "success", "run_attempt": attempt,
             "head_sha": self.SHA, "run_id": run_id, "id": i}
            for i, name in enumerate(("official-plugins", "macos (macos-15)", "macos (macos-15-intel)",
                                      "windows-media / build", "windows"), start=100)]}

    def check_runs(self, runs, jobs):
        paths = []
        responses = {f"repos/{self.REPO}/actions/workflows/check.yml/runs?head_sha={self.SHA}&per_page=100":
                     {"total_count": len(runs), "workflow_runs": runs}}
        responses.update({f"repos/{self.REPO}/actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100": data
                          for (run_id, attempt), data in jobs.items()})

        def fetch(path):
            paths.append(path)
            return responses[path]

        verdict = self.mod.checks(self.REPO, self.SHA, fetch)
        return verdict, paths

    def test_all_success_and_audit_url(self):
        for event in self.mod.TRUSTED_EVENTS:
            with self.subTest(event=event):
                run = self.run_data(event=event)
                (passed, reason), paths = self.check_runs([run], {(run["id"], 2): self.jobs_data()})
                self.assertTrue(passed)
                self.assertIn(run["html_url"], reason)
                self.assertIn("attempt 2", reason)
                self.assertEqual(len(paths), 2)

    def test_required_jobs_reject_bad_results(self):
        for case in ("cancelled", "skipped", "failure", "missing", "duplicate", "in_progress", "queued", "wrong_attempt"):
            with self.subTest(case=case):
                data = self.jobs_data()
                if case == "missing":
                    data["jobs"].pop()
                elif case == "duplicate":
                    data["jobs"].append(dict(data["jobs"][0]))
                elif case in ("in_progress", "queued"):
                    data["jobs"][0].update(status=case, conclusion=None)
                elif case == "wrong_attempt":
                    data["jobs"][0]["run_attempt"] = 1
                else:
                    data["jobs"][0]["conclusion"] = case
                data["total_count"] = len(data["jobs"])
                run = self.run_data()
                (passed, reason), _ = self.check_runs([run], {(run["id"], 2): data})
                self.assertFalse(passed)
                self.assertIn(str(run["id"]), reason)
                if case in ("in_progress", "queued"):
                    self.assertIn("Checks are still running; re-run this workflow after they finish.", reason)

    def test_untrusted_runs_ignored_without_fetching_jobs(self):
        for changes in ({"event": "pull_request"}, {"event": "merge_group"}, {"event": "workflow_dispatch"},
                        {"event": "schedule"}, {"head_branch": "codex/iris-next"}, {"head_branch": None},
                        {"head_repository": {"full_name": "fork/iris"}},
                        {"repository": {"full_name": "fork/iris"}}, {"head_repository": None},
                        {"path": ".github/workflows/other.yml"}, {"head_sha": "b" * 40}):
            with self.subTest(changes=changes):
                (passed, reason), paths = self.check_runs([self.run_data(**changes)], {})
                self.assertFalse(passed)
                self.assertIn("ignored", reason)
                self.assertEqual(len(paths), 1)

    def test_required_jobs_cannot_hide_failed_or_unfinished_run(self):
        for status, conclusion in [("completed", "failure"), ("in_progress", None), ("completed", "cancelled")]:
            with self.subTest(status=status, conclusion=conclusion):
                run = self.run_data(status=status, conclusion=conclusion)
                (passed, _), _ = self.check_runs([run], {(run["id"], 2): self.jobs_data()})
                self.assertFalse(passed)

    def test_only_latest_attempt_is_used(self):
        run, latest = self.run_data(), self.jobs_data()
        latest["jobs"][0]["conclusion"] = "failure"
        (passed, _), paths = self.check_runs([run], {
            (run["id"], 1): self.jobs_data(attempt=1), (run["id"], 2): latest})
        self.assertFalse(passed)
        self.assertFalse(any("/attempts/1/" in path for path in paths))

    def test_required_jobs_are_bound_to_the_exact_push(self):
        run = self.run_data(run_attempt=1)
        for change in ({"run_id": run["id"] - 1}, {"head_sha": "0" * 40}, {"head_sha": None},
                       {"run_attempt": True}, {"id": 101}):
            jobs = self.jobs_data(attempt=1)
            jobs["jobs"][0].update(change)
            with self.subTest(change=change):
                (passed, reason), _ = self.check_runs([run], {(run["id"], 1): jobs})
                self.assertFalse(passed)
                self.assertIn("official-plugins", reason)

    def test_a_fork_cannot_qualify_its_own_main_or_pick_a_stale_attempt(self):
        repo = "fork/iris"
        run = self.run_data(repository={"full_name": repo}, head_repository={"full_name": repo})
        fetch = Mock(side_effect=[dict(workflow_runs=[run], total_count=1), self.jobs_data()])
        passed, _ = self.mod.checks(repo, self.SHA, fetch)
        self.assertFalse(passed)
        fetch.assert_not_called()
        stale = self.run_data(run_attempt=1)
        latest = self.run_data(conclusion="failure")
        (passed, reason), paths = self.check_runs([stale, latest], {(stale["id"], 1): self.jobs_data(attempt=1)})
        self.assertFalse(passed)
        self.assertIn("duplicate", reason)
        self.assertEqual(len(paths), 1)

    def test_runs_are_not_combined_and_each_failure_is_reported(self):
        runs = [self.run_data(id=1), self.run_data(id=2)]
        jobs = {(1, 2): self.jobs_data(run_id=1), (2, 2): self.jobs_data(run_id=2)}
        jobs[(1, 2)]["jobs"][0]["conclusion"] = "failure"
        for job in jobs[(2, 2)]["jobs"][1:]:
            job["conclusion"] = "failure"
        (passed, reason), _ = self.check_runs(runs, jobs)
        self.assertFalse(passed)
        self.assertIn("run 1", reason)
        self.assertIn("run 2", reason)
        jobs[(2, 2)] = self.jobs_data(run_id=2)
        (passed, _), _ = self.check_runs(runs, jobs)
        self.assertTrue(passed)

    def test_pending_run_hint_and_no_runs(self):
        run = self.run_data(status="in_progress", conclusion=None)
        data = self.jobs_data()
        data["jobs"].pop()
        data["total_count"] = 4
        (passed, reason), _ = self.check_runs([run], {(run["id"], 2): data})
        self.assertFalse(passed)
        self.assertIn("Checks are still running; re-run this workflow after they finish.", reason)
        (passed, reason), paths = self.check_runs([], {})
        self.assertFalse(passed)
        self.assertIn(f"No Checks runs found for {self.SHA}.", reason)
        self.assertIn("push to main", reason)
        self.assertNotIn("workflow_dispatch", reason)
        self.assertEqual(len(paths), 1)

    def invoke(self, command, fetch, sha=None):
        args = [command, "--repo", self.REPO, "--sha", self.SHA if sha is None else sha]
        if command == "tag":
            args += ["--tag", "v0.0.6"]
        output = io.StringIO()
        with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
            result = self.mod.main(args, fetch=fetch)
        return result, output.getvalue()

    def test_lightweight_and_annotated_tags(self):
        for annotated in (False, True):
            with self.subTest(annotated=annotated):
                paths = []
                ref = f"repos/{self.REPO}/git/ref/tags/v0.0.6"
                target = "f" * 40
                responses = {ref: {"ref": "refs/tags/v0.0.6",
                                   "object": {"type": "tag" if annotated else "commit",
                                              "sha": target if annotated else self.SHA}},
                             f"repos/{self.REPO}/git/tags/{target}":
                             {"sha": target, "tag": "v0.0.6", "object": {"type": "commit", "sha": self.SHA}}}

                def fetch(path):
                    paths.append(path)
                    return responses[path]

                result, _ = self.invoke("tag", fetch)
                self.assertEqual(result, 0)
                self.assertEqual(paths, list(responses) if annotated else [ref])
                with patch.dict(responses[ref], ref="refs/tags/v0.0.5"):
                    self.assertEqual(self.invoke("tag", fetch)[0], 1)
                if annotated:
                    for mismatch in ({"tag": "v0.0.5"}, {"sha": "0" * 40}):
                        with patch.dict(responses[f"repos/{self.REPO}/git/tags/{target}"], mismatch):
                            self.assertEqual(self.invoke("tag", fetch)[0], 1)

    def test_tag_mismatch_invalid_object_and_depth_limit(self):
        for obj in ({"type": "commit", "sha": "b" * 40}, {"type": "tree", "sha": self.SHA},
                    {}, {"type": "tag", "sha": "invalid"}, {"type": "tag", "sha": "f" * 40}):
            with self.subTest(obj=obj):
                calls = []

                def fetch(path):
                    calls.append(path)
                    return {"ref": "refs/tags/v0.0.6", "sha": "f" * 40, "tag": "v0.0.6", "object": obj}

                result, output = self.invoke("tag", fetch)
                self.assertEqual(result, 1)
                self.assertLessEqual(len(calls), 1 + self.mod.MAX_TAG_DEPTH)
                if obj == {"type": "tag", "sha": "f" * 40}:
                    self.assertIn("depth exceeded", output)

    def test_api_errors_fail_closed(self):
        def fetch(path):
            raise RuntimeError("HTTP 404")

        for command in ("tag", "checks"):
            result, output = self.invoke(command, fetch)
            self.assertEqual(result, 1)
            self.assertIn("HTTP 404", output)

    def test_truncated_lists_fail_closed(self):
        run = self.run_data()
        for truncate_runs in (True, False):
            def fetch(path):
                data = ({"total_count": 1, "workflow_runs": [run]}
                        if "/workflows/" in path else self.jobs_data())
                if ("/workflows/" in path) == truncate_runs:
                    data["total_count"] += 1
                return data

            result, output = self.invoke("checks", fetch)
            self.assertEqual(result, 1)
            self.assertIn("total_count mismatch", output)

    def test_invalid_sha_rejected_before_fetch(self):
        def fetch(path):
            self.fail("invalid SHA must not fetch")

        for command in ("checks", "tag"):
            for sha in ("not-a-sha", "A" * 40, "a" * 39, "a" * 41, "g" * 40, "a" * 40 + "\n"):
                with self.subTest(command=command, sha=sha):
                    result, output = self.invoke(command, fetch, sha=sha)
                    self.assertEqual(result, 1)
                    self.assertIn("40 lowercase hexadecimal", output)

    def test_required_job_definitions_do_not_drift(self):
        root = Path(__file__).resolve().parents[1]
        check = (root / ".github/workflows/check.yml").read_text(encoding="utf-8")
        media = (root / ".github/workflows/media-sdk.yml").read_text(encoding="utf-8")
        for name in ("official-plugins", "macos", "windows", "windows-media"):
            self.assertRegex(check, rf"(?m)^  {name}:$")
        macos = re.search(r"(?ms)^  macos:\n(.*?)(?=^  [\w-]+:|\Z)", check).group(1)
        self.assertRegex(macos, r"runner: \[macos-15, macos-15-intel\]")
        self.assertRegex(check, r"(?m)^  windows-media:\n    uses: \./\.github/workflows/media-sdk\.yml$")
        self.assertRegex(media, r"(?m)^  build:$")


class PrebuiltMediaSdkTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.sources_lock = self.root / "sources.lock.json"
        self.build_media = self.root / "build-media.py"
        self.sources_lock.write_text('{"schema": 1}\n', encoding="utf-8", newline="\n")
        self.build_media.write_text("# media build recipe\n", encoding="utf-8", newline="\n")

    def make_sdk_tarball(
        self, path: Path, *, include_import_lib: bool = True, include_manifest: bool = True, extra_members=()
    ) -> Path:
        path.parent.mkdir(parents=True, exist_ok=True)
        with tarfile.open(path, "w:gz") as tf:
            files = [
                ("media-sdk/prefix/bin/libmpv-2.dll", b"dll-bytes"),
                ("media-sdk/prefix/include/mpv/client.h", b"/* header */"),
                ("media-sdk/compliance/corresponding-source.tar.gz", b"lgpl-source"),
            ]
            if include_import_lib:
                files.append(("media-sdk/prefix/lib/mpv.lib", b"import-lib"))
            if include_manifest:
                files.append(("media-sdk/compliance/build-manifest.json", b'{"files":{}}'))
            for name, payload in files:
                info = tarfile.TarInfo(name=name)
                info.size = len(payload)
                tf.addfile(info, io.BytesIO(payload))
            for item in extra_members:
                if item[0] == "file":
                    _, name, payload = item
                    info = tarfile.TarInfo(name=name)
                    info.size = len(payload)
                    tf.addfile(info, io.BytesIO(payload))
                elif item[0] == "symlink":
                    _, name, target = item
                    info = tarfile.TarInfo(name=name)
                    info.type = tarfile.SYMTYPE
                    info.linkname = target
                    tf.addfile(info)
        return path

    def make_valid_assets_and_lock(self, tag: str = "media-sdk-v1") -> tuple[Path, dict]:
        assets_dir = self.root / "assets"
        for target in fetch_media_sdk.TARGETS:
            self.make_sdk_tarball(assets_dir / f"media-sdk-{target}.tar.gz")
        doc = fetch_media_sdk.build_lock_document(
            tag,
            "Alpenl/iris",
            assets_dir,
            sources_lock=self.sources_lock,
            build_media=self.build_media,
        )
        return assets_dir, doc

    def test_media_consumer_verifies_local_candidate_before_publication(self):
        folder, lock = self.make_valid_assets_and_lock()
        with patch.object(fetch_media_sdk, "_download_verified", side_effect=AssertionError("network")):
            fetch_media_sdk.verify_candidate_archives(lock, folder)
            entry = folder / "media-sdk-macos-arm64.tar.gz"
            entry.write_bytes(b"different")
            with self.assertRaisesRegex(RuntimeError, "macos-arm64"):
                fetch_media_sdk.verify_candidate_archives(lock, folder)
            entry.unlink()
            with self.assertRaisesRegex(RuntimeError, "macos-arm64"):
                fetch_media_sdk.verify_candidate_archives(lock, folder)
        workflow = (RELEASE_DIR.parents[1] / ".github/workflows/media-sdk-release.yml").read_text(encoding="utf-8")
        self.assertIn('--lock "$STAGE/media-sdk-prebuilt.lock.json" --assets-dir "$STAGE"', workflow)

    def test_validate_prebuilt_lock_accepts_unpinned_and_pinned(self):
        unpinned = {
            "schema": 1,
            "release_tag": "",
            "sources_lock_sha256": "",
            "build_media_sha256": "",
            "targets": {},
        }
        fetch_media_sdk.validate_prebuilt_lock(unpinned)
        _, doc = self.make_valid_assets_and_lock()
        fetch_media_sdk.validate_prebuilt_lock(doc)

    def test_validate_command_requires_fresh_pins_offline(self):
        _, valid = self.make_valid_assets_and_lock()
        lock_path = self.root / "prebuilt.json"
        real_freshness = fetch_media_sdk.freshness_reason
        def local_freshness(lock, target):
            return real_freshness(lock, target, sources_lock=self.sources_lock, build_media=self.build_media)

        for case in ("fresh", "sources", "build", "missing"):
            with self.subTest(case=case):
                doc = json.loads(json.dumps(valid))
                if case == "sources":
                    doc["sources_lock_sha256"] = "0" * 64
                elif case == "build":
                    doc["build_media_sha256"] = "0" * 64
                elif case == "missing":
                    doc["targets"] = {}
                lock_path.write_text(json.dumps(doc), encoding="utf-8")
                with patch.object(fetch_media_sdk, "freshness_reason", side_effect=local_freshness), \
                     patch.object(fetch_media_sdk.urllib.request, "build_opener", side_effect=AssertionError("no network")), \
                     patch("sys.stderr", new_callable=io.StringIO) as err, \
                     patch("sys.stdout", new_callable=io.StringIO):
                    result = fetch_media_sdk.main(["validate", "--lock", str(lock_path)])
                self.assertEqual(result, 0 if case == "fresh" else 1)
                if case != "fresh":
                    self.assertIn("workflow_dispatch", err.getvalue())
                    self.assertIn("write-lock", err.getvalue())
                    self.assertIn("same PR", err.getvalue())
                    self.assertIn({"sources": "sources.lock.json changed", "build": "build-media.py changed", "missing": "no prebuilt pin"}[case], err.getvalue())

    def test_validate_prebuilt_lock_rejects_invalid_inputs(self):
        _, valid = self.make_valid_assets_and_lock()
        cases = []

        bad_schema = json.loads(json.dumps(valid))
        bad_schema["schema"] = 2
        cases.append(("schema", bad_schema))

        extra_key = json.loads(json.dumps(valid))
        extra_key["extra"] = True
        cases.append(("extra_key", extra_key))

        bad_tag = json.loads(json.dumps(valid))
        bad_tag["release_tag"] = "v0.0.11"
        cases.append(("bad_tag", bad_tag))

        bad_target = json.loads(json.dumps(valid))
        bad_target["targets"]["linux-x86_64"] = bad_target["targets"]["macos-arm64"]
        cases.append(("bad_target", bad_target))

        http_url = json.loads(json.dumps(valid))
        http_url["targets"]["macos-arm64"]["url"] = http_url["targets"]["macos-arm64"]["url"].replace("https://", "http://")
        cases.append(("http_url", http_url))

        evil_host = json.loads(json.dumps(valid))
        evil_host["targets"]["macos-arm64"]["url"] = "https://evil.example/Alpenl/iris/releases/download/media-sdk-v1/media-sdk-macos-arm64.tar.gz"
        cases.append(("evil_host", evil_host))

        query_url = json.loads(json.dumps(valid))
        query_url["targets"]["macos-arm64"]["url"] += "?token=abc"
        cases.append(("query_url", query_url))

        wrong_suffix = json.loads(json.dumps(valid))
        wrong_suffix["targets"]["macos-arm64"]["url"] = wrong_suffix["targets"]["macos-x86_64"]["url"]
        cases.append(("wrong_suffix", wrong_suffix))

        bad_sha = json.loads(json.dumps(valid))
        bad_sha["targets"]["macos-arm64"]["sha256"] = "not-a-sha256"
        cases.append(("bad_sha", bad_sha))

        missing_recipe_sha = json.loads(json.dumps(valid))
        missing_recipe_sha["sources_lock_sha256"] = ""
        cases.append(("missing_recipe_sha", missing_recipe_sha))

        for label, doc in cases:
            with self.subTest(label=label):
                with self.assertRaises(RuntimeError):
                    fetch_media_sdk.validate_prebuilt_lock(doc)

    def test_freshness_reason_tracks_recipe_hashes_with_crlf_normalization(self):
        _, doc = self.make_valid_assets_and_lock()
        self.assertIsNone(
            fetch_media_sdk.freshness_reason(
                doc, "windows-x86_64", sources_lock=self.sources_lock, build_media=self.build_media
            )
        )
        # Rewriting with Windows CRLF line endings must keep the same recipe hash.
        self.sources_lock.write_bytes(b'{"schema": 1}\r\n')
        self.build_media.write_bytes(b"# media build recipe\r\n")
        self.assertIsNone(
            fetch_media_sdk.freshness_reason(
                doc, "windows-x86_64", sources_lock=self.sources_lock, build_media=self.build_media
            )
        )

        # Updating sources.lock.json invalidates the pin.
        self.sources_lock.write_text('{"schema": 1, "bump": true}\n', encoding="utf-8", newline="\n")
        reason = fetch_media_sdk.freshness_reason(
            doc, "windows-x86_64", sources_lock=self.sources_lock, build_media=self.build_media
        )
        self.assertIn("sources.lock.json changed", reason)

        # Updating build-media.py invalidates the pin.
        self.sources_lock.write_text('{"schema": 1}\n', encoding="utf-8", newline="\n")
        self.build_media.write_text("# updated recipe\n", encoding="utf-8", newline="\n")
        reason = fetch_media_sdk.freshness_reason(
            doc, "windows-x86_64", sources_lock=self.sources_lock, build_media=self.build_media
        )
        self.assertIn("build-media.py changed", reason)

        # Removing a target falls back cleanly.
        self.build_media.write_text("# media build recipe\n", encoding="utf-8", newline="\n")
        doc["targets"].pop("windows-x86_64")
        reason = fetch_media_sdk.freshness_reason(
            doc, "windows-x86_64", sources_lock=self.sources_lock, build_media=self.build_media
        )
        self.assertIn("no prebuilt pin configured", reason)

    def test_fetch_prebuilt_falls_back_when_unpinned_or_stale_without_network(self):
        lock_path = self.root / "prebuilt.lock.json"
        lock_path.write_text(
            json.dumps({
                "schema": 1,
                "release_tag": "",
                "sources_lock_sha256": "",
                "build_media_sha256": "",
                "targets": {},
            }),
            encoding="utf-8",
            newline="\n",
        )
        gh_out = self.root / "github_output.txt"
        out_archive = self.root / "out/media-sdk.tar.gz"
        with patch.object(fetch_media_sdk.urllib.request, "build_opener", side_effect=AssertionError("no network")), \
             contextlib.redirect_stdout(io.StringIO()):
            reused = fetch_media_sdk.fetch_prebuilt(
                "macos-arm64",
                out_archive,
                lock_path=lock_path,
                sources_lock=self.sources_lock,
                build_media=self.build_media,
                github_output=gh_out,
            )
        self.assertFalse(reused)
        self.assertFalse(out_archive.exists())
        self.assertEqual(gh_out.read_text(encoding="utf-8"), "reused=false\n")

    def test_fetch_prebuilt_downloads_verifies_and_fails_closed_on_digest_mismatch(self):
        assets_dir, doc = self.make_valid_assets_and_lock()
        lock_path = self.root / "prebuilt.lock.json"
        lock_path.write_text(json.dumps(doc), encoding="utf-8", newline="\n")
        expected_bytes = (assets_dir / "media-sdk-macos-arm64.tar.gz").read_bytes()

        class FakeOpener:
            def __init__(self, payload: bytes):
                self.payload = payload

            def open(self, req, timeout=None):
                return io.BytesIO(self.payload)

        out_archive = self.root / "out/media-sdk.tar.gz"
        gh_out = self.root / "gh_ok.txt"
        with patch.object(fetch_media_sdk.urllib.request, "build_opener", return_value=FakeOpener(expected_bytes)), \
             contextlib.redirect_stdout(io.StringIO()):
            reused = fetch_media_sdk.fetch_prebuilt(
                "macos-arm64",
                out_archive,
                lock_path=lock_path,
                sources_lock=self.sources_lock,
                build_media=self.build_media,
                github_output=gh_out,
            )
        self.assertTrue(reused)
        self.assertEqual(out_archive.read_bytes(), expected_bytes)
        self.assertEqual(gh_out.read_text(encoding="utf-8"), "reused=true\n")

        # Corrupted payload must fail closed rather than silently falling back.
        bad_out = self.root / "out/corrupt.tar.gz"
        bad_gh_out = self.root / "gh_bad.txt"
        with patch.object(fetch_media_sdk.urllib.request, "build_opener", return_value=FakeOpener(b"tampered")), \
             contextlib.redirect_stdout(io.StringIO()):
            with self.assertRaisesRegex(RuntimeError, "SHA-256 mismatch"):
                fetch_media_sdk.fetch_prebuilt(
                    "macos-arm64",
                    bad_out,
                    lock_path=lock_path,
                    sources_lock=self.sources_lock,
                    build_media=self.build_media,
                    github_output=bad_gh_out,
                )
        self.assertFalse(bad_out.exists())
        self.assertFalse(bad_gh_out.exists())

        # Redirect host allowlist enforcement.
        fetch_media_sdk.trusted_https_url(
            "https://objects.githubusercontent.com/bucket/media-sdk.tar.gz?sig=1", allow_redirect_hosts=True
        )
        fetch_media_sdk.trusted_https_url(
            "https://release-assets.githubusercontent.com/bucket/media-sdk.tar.gz?sig=1", allow_redirect_hosts=True
        )
        with self.assertRaises(RuntimeError):
            fetch_media_sdk.trusted_https_url("https://evil.example/media-sdk.tar.gz", allow_redirect_hosts=True)

    def test_repack_test_runtime_filters_normalizes_and_rejects_unsafe_members(self):
        full = self.make_sdk_tarball(
            self.root / "full.tar.gz",
            extra_members=[("file", "./media-sdk/prefix/bin/avcodec-61.dll", b"codec")],
        )
        slim = self.root / "slim.tar.gz"
        fetch_media_sdk.repack_test_runtime(full, slim)
        with tarfile.open(slim, "r:gz") as tf:
            names = sorted(tf.getnames())
            self.assertEqual(tf.extractfile("media-sdk/compliance/build-manifest.json").read(), b'{"files":{}}')
        self.assertEqual(
            names,
            [
                "media-sdk/compliance/build-manifest.json",
                "media-sdk/prefix/bin/avcodec-61.dll",
                "media-sdk/prefix/bin/libmpv-2.dll",
                "media-sdk/prefix/include/mpv/client.h",
                "media-sdk/prefix/lib/mpv.lib",
            ],
        )

        # Missing mpv.lib must fail closed.
        missing_lib = self.make_sdk_tarball(self.root / "missing-lib.tar.gz", include_import_lib=False)
        out_missing = self.root / "out-missing.tar.gz"
        with self.assertRaisesRegex(RuntimeError, "missing expected Windows test runtime files"):
            fetch_media_sdk.repack_test_runtime(missing_lib, out_missing)
        self.assertFalse(out_missing.exists())

        missing_manifest = self.make_sdk_tarball(self.root / "no-manifest.tar.gz", include_manifest=False)
        with self.assertRaisesRegex(RuntimeError, "missing expected Windows test runtime files.*build-manifest.json"):
            fetch_media_sdk.repack_test_runtime(missing_manifest, out_missing)
        self.assertFalse(out_missing.exists())

        duplicate = self.make_sdk_tarball(
            self.root / "duplicate.tar.gz",
            extra_members=[("file", "./media-sdk/compliance/build-manifest.json", b"{}")],
        )
        with self.assertRaisesRegex(RuntimeError, "duplicate Windows runtime file"):
            fetch_media_sdk.repack_test_runtime(duplicate, out_missing)
        self.assertFalse(out_missing.exists())

        # Path traversal member must be rejected.
        traversal = self.make_sdk_tarball(
            self.root / "traversal.tar.gz",
            extra_members=[("file", "media-sdk/prefix/bin/../../evil.dll", b"bad")],
        )
        with self.assertRaisesRegex(RuntimeError, "Unsafe tar member path"):
            fetch_media_sdk.repack_test_runtime(traversal, self.root / "out-traversal.tar.gz")

        # Symlink inside runtime bin must be rejected.
        symlinked = self.make_sdk_tarball(
            self.root / "symlink.tar.gz",
            extra_members=[("symlink", "media-sdk/prefix/bin/link.dll", "/etc/passwd")],
        )
        with self.assertRaisesRegex(RuntimeError, "Unexpected symlink"):
            fetch_media_sdk.repack_test_runtime(symlinked, self.root / "out-symlink.tar.gz")

    def test_zip_extract_rejects_unsafe_paths_links_and_collisions(self):
        def make_zip(path, entries):
            with zipfile.ZipFile(path, "w") as archive:
                for kind, name, payload in entries:
                    if kind == "file":
                        archive.writestr(name, payload)
                    elif kind == "symlink":
                        info = zipfile.ZipInfo(name)
                        info.create_system = 3
                        info.external_attr = (0o120777 << 16)
                        archive.writestr(info, payload)
                    else:
                        raise AssertionError(kind)

        unsafe = (
            "../escape.txt",
            "root/../escape.txt",
            "/absolute.txt",
            "C:/absolute.txt",
            r"\\server\share\escape.txt",
            r"..\escape.txt",
            "root//escape.txt",
            "root/./escape.txt",
        )
        for index, name in enumerate(unsafe):
            with self.subTest(name=name):
                archive = self.root / f"unsafe-{index}.zip"
                make_zip(archive, [("file", name, b"bad")])
                destination = self.root / f"unsafe-{index}"
                with self.assertRaisesRegex(RuntimeError, "Unsafe ZIP member path"):
                    build_media.extract(archive, destination)
                self.assertFalse((self.root / "escape.txt").exists())

        symlink = self.root / "symlink.zip"
        make_zip(symlink, [("symlink", "root/link", b"../../outside")])
        with self.assertRaisesRegex(RuntimeError, "Unexpected symlink"):
            build_media.extract(symlink, self.root / "symlink-out")

        duplicate = self.root / "duplicate.zip"
        make_zip(duplicate, [("file", "root/Thing", b"one"), ("file", "root/thing", b"two")])
        with self.assertRaisesRegex(RuntimeError, "Duplicate ZIP member path"):
            build_media.extract(duplicate, self.root / "duplicate-out")

        file_parent = self.root / "file-parent.zip"
        make_zip(file_parent, [("file", "root/bin", b"file"), ("file", "root/bin/tool", b"child")])
        with self.assertRaisesRegex(RuntimeError, "file parent"):
            build_media.extract(file_parent, self.root / "file-parent-out")

    def test_zip_extract_preserves_root_stripping_for_valid_archive(self):
        archive = self.root / "valid.zip"
        with zipfile.ZipFile(archive, "w") as zip_file:
            zip_file.writestr("toolchain/bin/compiler.exe", b"compiler")
            zip_file.writestr("toolchain/include/", b"")
        destination = self.root / "valid-out"
        build_media.extract(archive, destination)
        self.assertEqual((destination / "bin/compiler.exe").read_bytes(), b"compiler")
        self.assertTrue((destination / "include").is_dir())

    def test_media_sdk_release_workflow_and_lock_contracts(self):
        root = Path(__file__).resolve().parents[1]
        release_wf = (root / ".github/workflows/media-sdk-release.yml").read_text(encoding="utf-8")
        policy_wf = (root / ".github/workflows/release-policy.yml").read_text(encoding="utf-8")
        self.assertIn("'media-sdk-v*'", release_wf)
        self.assertIn("uses: ./.github/workflows/media-sdk.yml", release_wf)
        self.assertIn("force_source_build: true", release_wf)
        self.assertIn("--prerelease", release_wf)
        self.assertIn("--latest=false", release_wf)
        # Match the concrete SDK files and both workflow extensions on both event paths.
        for event in ("pull_request", "push"):
            selection = re.search(rf"(?m)^  {event}:\n    paths: \[(.+)\]$", policy_wf)
            self.assertIsNotNone(selection, event)
            patterns = re.findall(r"'([^']+)'", selection[1])
            for path in (
                ".github/workflows/media-sdk.yml", ".github/workflows/media-sdk-release.yml",
                ".github/workflows/documentation.yml", ".github/workflows/future.yaml",
                "apps/desktop/Cargo.toml", "tools/import/Cargo.toml", "plugins/bundled/guides/plugin.json",
                "sdk/typescript/package-lock.json", "build/media/linux.toml", "contracts/public.json",
                "Resources/icon.svg", "resources/icon.svg", "scripts/test_verify_payload.py",
            ):
                self.assertTrue(any(fnmatchcase(path, pattern) for pattern in patterns), (event, path))
                self.assertFalse(any(fnmatchcase(path, pattern[1:]) for pattern in patterns
                                     if pattern.startswith("!")), (event, path))
        self.assertIn("workflows=(.github/workflows/*.yml .github/workflows/*.yaml)", policy_wf)
        self.assertIn('"${workflows[@]}"', policy_wf)
        self.assertIn("fetch-media-sdk.py validate", policy_wf)
        lock = json.loads((root / "scripts/release/media-sdk-prebuilt.lock.json").read_text(encoding="utf-8"))
        fetch_media_sdk.validate_prebuilt_lock(lock)


def fake_media_report(args):
    sdk = Path(args[args.index("--sdk") + 1])
    manifest = json.loads((sdk / "compliance/build-manifest.json").read_text(encoding="utf-8"))
    report = Path(args[args.index("--report") + 1])
    report.write_text(json.dumps({"target": manifest["target"], "ffmpeg": {}, "mpv-version": "0.42",
                                  "avs3": {"video-format": "avs3"}}), encoding="utf-8")
    return "decoder diagnostic\n"


class ReleasePipelineSpeedupTests(unittest.TestCase):
    def _make_fake_workspace(self, root: Path, *, version: str = "0.0.14") -> tuple[Path, dict]:
        (root / "Cargo.toml").write_text(
            f'[workspace.package]\nversion = "{version}"\n', encoding="utf-8", newline="\n"
        )
        (root / "Cargo.lock").write_text(
            'version = 4\n\n[[package]]\nname = "demo"\nversion = "0.1.0"\n'
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
            f'checksum = "{"a" * 64}"\n',
            encoding="utf-8",
            newline="\n",
        )
        (root / "deny.toml").write_text("[licenses]\nallow = ['MIT']\n", encoding="utf-8", newline="\n")
        (root / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.100.0"\n', encoding="utf-8", newline="\n")
        (root / "LICENSE-MIT").write_text("MIT License\n", encoding="utf-8", newline="\n")
        (root / "crates/iris").mkdir(parents=True)
        (root / "crates/iris/Cargo.toml").write_text('[package]\nname = "iris"\n', encoding="utf-8", newline="\n")
        (root / "Resources/Fonts").mkdir(parents=True)
        (root / "Resources/Fonts/Demo-OFL.txt").write_text("OFL\n", encoding="utf-8", newline="\n")
        (root / "scripts/release").mkdir(parents=True)
        (root / "scripts/release/package.py").write_text("# package recipe\n", encoding="utf-8", newline="\n")
        real_lock_path = RELEASE_DIR / "sources.lock.json"
        lock = json.loads(real_lock_path.read_text(encoding="utf-8"))
        (root / "scripts/release/sources.lock.json").write_text(
            json.dumps(lock, indent=2) + "\n", encoding="utf-8", newline="\n"
        )
        return root / "scripts/release/sources.lock.json", lock

    def _make_fake_sdk(self, sdk_dir: Path, lock: dict, *, target: str = "macos-x86_64") -> Path:
        prefix = sdk_dir / "prefix"
        compliance = sdk_dir / "compliance"
        (prefix / "lib").mkdir(parents=True)
        compliance.mkdir(parents=True)
        dylib = prefix / "lib/libmpv.2.dylib"
        dylib.write_bytes(b"fake-mach-o-x86_64")
        (compliance / "sources.lock.json").write_text(
            json.dumps(lock, indent=2) + "\n", encoding="utf-8", newline="\n"
        )
        (compliance / "corresponding-source.tar.gz").write_bytes(b"fake-media-source")
        manifest = {
            "schema": 1,
            "target": target,
            "source_date_epoch": lock["source_date_epoch"],
            "sources": {name: lock["sources"][name] for name in ("ffmpeg", "mpv")},
            "ffmpeg": {"gpl": False, "version3": False, "nonfree": False, "chromaprint": False, "shared": True},
            "mpv": {"gpl": False, "libmpv": True, "cplayer": False},
            "files": {"lib/libmpv.2.dylib": package.sha(dylib)},
        }
        (compliance / "build-manifest.json").write_text(
            json.dumps(manifest, indent=2) + "\n", encoding="utf-8", newline="\n"
        )
        return sdk_dir

    @staticmethod
    def _fake_cargo_subprocess(cmd, **_kwargs):
        if cmd[:2] == ["xcrun", "clang++"] and "-fapplication-extension" in cmd:
            binary = Path(cmd[cmd.index("-o") + 1])
            binary.write_bytes(b"quick-look")
            return subprocess.CompletedProcess(cmd, 0)
        if cmd[:2] == ["otool", "-L"] and Path(cmd[2]).name == "IrisThumbnails":
            return subprocess.CompletedProcess(cmd, 0, stdout="IrisThumbnails:\n\t@rpath/a.dylib\n")
        if cmd[:2] == ["cargo", "vendor"]:
            vendor_dir = Path(cmd[-1])
            crate_dir = vendor_dir / "demo-0.1.0"
            (crate_dir / "src").mkdir(parents=True)
            lib_rs = crate_dir / "src/lib.rs"
            lic = crate_dir / "LICENSE-MIT"
            manifest = crate_dir / "Cargo.toml"
            manifest.write_bytes(b'[package]\nname = "demo"\nversion = "0.1.0"\nlicense = "MIT"\n')
            lib_rs.write_text("pub fn ok() {}\n", encoding="utf-8", newline="\n")
            lic.write_text("MIT\n", encoding="utf-8", newline="\n")
            checksums = {
                "package": "a" * 64,
                "files": {
                    "Cargo.toml": package.sha(manifest),
                    "src/lib.rs": package.sha(lib_rs),
                    "LICENSE-MIT": package.sha(lic),
                }
            }
            (crate_dir / ".cargo-checksum.json").write_text(
                json.dumps(checksums) + "\n", encoding="utf-8", newline="\n"
            )
            config = ('[source.crates-io]\nreplace-with = "vendored-sources"\n'
                      f'[source.vendored-sources]\ndirectory = "{str(vendor_dir).replace(chr(92), chr(92) * 2)}"\n')
            return subprocess.CompletedProcess(cmd, 0, stdout=config, stderr="")
        if cmd[:2] == ["cargo", "metadata"]:
            meta = {
                "packages": [
                    {
                        "name": "demo",
                        "version": "0.1.0",
                        "source": "registry+https://github.com/rust-lang/crates.io-index",
                        "license": "MIT",
                        "license_file": None,
                    }
                ]
            }
            return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(meta), stderr="")
        raise AssertionError(f"Unexpected subprocess.run command: {cmd}")

    def test_prepare_rust_only_and_reuse_rust_happy_path_and_tamper_rejection(self):
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory).resolve()
            fake_root = tmp / "repo"
            fake_root.mkdir()
            lock_path, lock = self._make_fake_workspace(fake_root)
            self.enterContext(patch.object(package, "ROOT", fake_root))
            rust_out = tmp / "rust-source"
            ran = []

            def fake_run(args, cwd=None, env=None):
                ran.append(list(map(str, args)))
                return ""

            with patch.object(package, "ROOT", fake_root), \
                 patch.object(package._media, "LOCK", lock_path), \
                 patch.object(package, "run", side_effect=fake_run), \
                 patch.object(package.subprocess, "run", side_effect=self._fake_cargo_subprocess):
                # Works without --sdk and without --mode.
                with patch.object(sys, "argv", ["package.py", "--output", str(rust_out), "--version", "0.0.14", "--prepare-rust-only"]):
                    package.main()
                # Also accepts explicit --mode release with --prepare-rust-only.
                rust_out_rel = tmp / "rust-source-rel"
                with patch.object(sys, "argv", ["package.py", "--output", str(rust_out_rel), "--version", "0.0.14", "--mode", "release", "--prepare-rust-only"]):
                    package.main()

                # Reject invalid CLI combinations.
                for bad_argv in (
                    ["package.py", "--output", str(tmp / "bad1"), "--version", "0.0.14", "--prepare-rust-only", "--reuse-rust", str(rust_out)],
                    ["package.py", "--output", str(tmp / "bad2"), "--version", "0.0.14", "--prepare-only"],
                    ["package.py", "--sdk", str(tmp / "sdk"), "--output", str(tmp / "bad3"), "--version", "0.0.14", "--prepare-only"],
                ):
                    with patch.object(sys, "argv", bad_argv), contextlib.redirect_stderr(io.StringIO()):
                        with self.assertRaises(SystemExit) as ctx:
                            package.main()
                        self.assertEqual(ctx.exception.code, 2)

            self.assertIn(
                ["cargo", "deny", "--locked", "check", "advisories", "licenses", "bans", "sources"],
                ran,
            )
            self.assertFalse((rust_out / "unsigned/compliance/rust-vendor").exists())
            archive = rust_out / "unsigned/source/rust-corresponding-source.tar.gz"
            self.assertTrue(archive.is_file())
            package.verify_vendor_archive(archive, (fake_root / "Cargo.lock").read_bytes())
            with tarfile.open(archive, "r:gz") as tf:
                members = tf.getmembers()
                self.assertTrue(members)
                for member in members:
                    self.assertEqual(member.mtime, lock["source_date_epoch"])
                    self.assertEqual(member.uid, 0)
                    self.assertEqual(member.gid, 0)

            checkpoint = json.loads((rust_out / "package-checkpoint.json").read_text(encoding="utf-8"))
            self.assertTrue(checkpoint["license_gate"])
            self.assertTrue(checkpoint["rust_notices"])
            self.assertEqual(checkpoint["rust_source"], package.sha(archive))
            self.assertEqual(checkpoint["prepared"], package.tree_hashes(rust_out / "unsigned"))
            self.assertEqual(checkpoint["identity"]["source_date_epoch"], lock["source_date_epoch"])

            # Happy-path reuse_rust.
            with patch.object(package, "ROOT", fake_root):
                app_hashes = package.application_inputs()
            dest = tmp / "consumer"
            notices = dest / "compliance"
            archive_dir = dest / "source"
            notices.mkdir(parents=True)
            archive_dir.mkdir(parents=True)
            state = {"identity": {"application": dict(app_hashes)}}
            package.reuse_rust(rust_out, state, notices, archive_dir, source_date_epoch=lock["source_date_epoch"])
            self.assertTrue(state["rust_notices"])
            self.assertEqual(state["rust_source"], package.sha(archive))
            self.assertTrue((archive_dir / "rust-corresponding-source.tar.gz").is_file())
            self.assertTrue((notices / "rust-license-manifest.json").is_file())
            self.assertTrue((notices / "cargo-vendor-config.toml").is_file())
            self.assertTrue((notices / "rust-licenses/demo-0.1.0/LICENSE-MIT").is_file())

            # Input mismatch rejections.
            for mutated_key in (
                "Cargo.lock",
                "deny.toml",
                "scripts/release/package.py",
                "rust-toolchain.toml",
                "scripts/release/rebuild.py",
                "scripts/release/sources.lock.json",
                "crates/iris/Cargo.toml",
                "LICENSE-MIT",
                "third_party/renderer/src/lib.rs",
                "third_party/renderer/LICENSE-APACHE",
                "third_party/renderer/NOTICE",
            ):
                with self.subTest(mutated_key=mutated_key):
                    bad_app = dict(app_hashes)
                    bad_app[mutated_key] = "0" * 64
                    with self.assertRaisesRegex(RuntimeError, "inputs changed"):
                        package.reuse_rust(rust_out, {"identity": {"application": bad_app}}, notices, archive_dir)

            extra_cargo_app = dict(app_hashes)
            extra_cargo_app["crates/extra/Cargo.toml"] = "1" * 64
            with self.assertRaisesRegex(RuntimeError, "inputs changed"):
                package.reuse_rust(rust_out, {"identity": {"application": extra_cargo_app}}, notices, archive_dir)

            with self.assertRaisesRegex(RuntimeError, "timestamp epoch missing or changed"):
                package.reuse_rust(
                    rust_out,
                    {"identity": {"application": dict(app_hashes)}},
                    notices,
                    archive_dir,
                    source_date_epoch=lock["source_date_epoch"] + 1,
                )

            # Stripping or corrupting source_date_epoch on a rust-source checkpoint must fail closed.
            for label, mutate_epoch in (
                ("missing", lambda ident: ident.pop("source_date_epoch", None)),
                ("bool", lambda ident: ident.__setitem__("source_date_epoch", True)),
            ):
                with self.subTest(epoch_tamper=label):
                    bad_epoch = tmp / f"bad-epoch-{label}"
                    shutil.copytree(rust_out, bad_epoch)
                    cp_e = json.loads((bad_epoch / "package-checkpoint.json").read_text(encoding="utf-8"))
                    mutate_epoch(cp_e["identity"])
                    (bad_epoch / "package-checkpoint.json").write_text(json.dumps(cp_e), encoding="utf-8")
                    with self.assertRaisesRegex(RuntimeError, "timestamp epoch missing or changed"):
                        package.reuse_rust(
                            bad_epoch,
                            {"identity": {"application": dict(app_hashes)}},
                            notices,
                            archive_dir,
                            source_date_epoch=lock["source_date_epoch"],
                        )

            # Tampering prior artifacts or checkpoint must fail closed.
            tampered_prior = tmp / "tampered-prior"
            shutil.copytree(rust_out, tampered_prior)
            (tampered_prior / "unsigned/compliance/rust-license-manifest.json").write_text("[]\n", encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "valid preparation checkpoint"):
                package.reuse_rust(tampered_prior, {"identity": {"application": dict(app_hashes)}}, notices, archive_dir)
            # Rehashing the outer checkpoint cannot conceal removed upstream notices.
            checkpoint_path = tampered_prior / "package-checkpoint.json"
            checkpoint = json.loads(checkpoint_path.read_bytes())
            checkpoint["prepared"] = package.tree_hashes(tampered_prior / "unsigned")
            checkpoint_path.write_text(json.dumps(checkpoint))
            with self.assertRaisesRegex(ValueError, "Rust license inventory"):
                package.reuse_rust(tampered_prior, {"identity": {"application": dict(app_hashes)}}, notices, archive_dir)

            # The Iris license is copied outside rust-licenses and also needs an independent source digest.
            name = "LICENSE-MIT"
            altered = tmp / f"wrong-{name}"
            shutil.copytree(rust_out, altered)
            (altered / "unsigned/compliance" / name).write_bytes(b"replacement terms")
            checkpoint_path = altered / "package-checkpoint.json"
            checkpoint = json.loads(checkpoint_path.read_bytes())
            checkpoint["prepared"] = package.tree_hashes(altered / "unsigned")
            checkpoint_path.write_text(json.dumps(checkpoint))
            with self.assertRaisesRegex(RuntimeError, "Iris license"):
                package.reuse_rust(altered, {"identity": {"application": dict(app_hashes)}}, notices, archive_dir)

            # Tampering archive contents AND recomputing tree_hashes/rust_source still fails verify_vendor_archive.
            tampered_tar = tmp / "tampered-tar"
            shutil.copytree(rust_out, tampered_tar)
            tar_path = tampered_tar / "unsigned/source/rust-corresponding-source.tar.gz"
            with tarfile.open(tar_path, "w:gz") as tf:
                bad_src = b"pub fn tampered() {}\n"
                good_ck = json.dumps({"files": {"src/lib.rs": "0" * 64}}).encode("utf-8")
                for name, data in (("demo-0.1.0/src/lib.rs", bad_src), ("demo-0.1.0/.cargo-checksum.json", good_ck)):
                    info = tarfile.TarInfo(name)
                    info.size = len(data)
                    tf.addfile(info, io.BytesIO(data))
            cp = json.loads((tampered_tar / "package-checkpoint.json").read_text(encoding="utf-8"))
            cp["rust_source"] = package.sha(tar_path)
            cp["prepared"] = package.tree_hashes(tampered_tar / "unsigned")
            (tampered_tar / "package-checkpoint.json").write_text(json.dumps(cp), encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "checksum mismatch"):
                package.reuse_rust(tampered_tar, {"identity": {"application": dict(app_hashes)}}, notices, archive_dir)

            # Missing license_gate or rust_notices in prior checkpoint must fail closed.
            no_gate = tmp / "no-gate"
            shutil.copytree(rust_out, no_gate)
            cp2 = json.loads((no_gate / "package-checkpoint.json").read_text(encoding="utf-8"))
            cp2["license_gate"] = False
            (no_gate / "package-checkpoint.json").write_text(json.dumps(cp2), encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "license gate"):
                package.reuse_rust(no_gate, {"identity": {"application": dict(app_hashes)}}, notices, archive_dir)

            no_notices = tmp / "no-notices"
            shutil.copytree(rust_out, no_notices)
            cp3 = json.loads((no_notices / "package-checkpoint.json").read_text(encoding="utf-8"))
            cp3["rust_notices"] = False
            (no_notices / "package-checkpoint.json").write_text(json.dumps(cp3), encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "completed Rust notices"):
                package.reuse_rust(no_notices, {"identity": {"application": dict(app_hashes)}}, notices, archive_dir)

    def test_local_macos_identity_signs_after_preparation_and_pins_resumed_payload(self):
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory).resolve()
            root = tmp / "repo"
            root.mkdir()
            lock_path, lock = self._make_fake_workspace(root)
            sdk = self._make_fake_sdk(tmp / "sdk", lock)
            (root / "Resources/AppIcon.icns").write_bytes(b"icon")
            entitlements = (package.ROOT / "Resources/Iris.entitlements").read_text(encoding="utf-8")
            (root / "Resources/Iris.entitlements").write_text(entitlements, encoding="utf-8")
            dist = tmp / "dist"
            app = dist / "stage/Iris.app"
            pin = "ab" * 32
            credentials = {"IRIS_MAC_CONTINUITY_P12_BASE64": "YWJj",
                           "IRIS_MAC_CONTINUITY_PASSWORD": "test-password",
                           "IRIS_MAC_CONTINUITY_SHA256": pin.upper()}
            with patch.dict(os.environ, credentials, clear=True):
                identity_type = type(package.macos_identity.take_identity(allowed=True))
            keychain = tmp / "fixture.keychain-db"
            sha1 = "1" * 40
            events, signed = [], []

            @contextlib.contextmanager
            def signer(identity):
                events.append("open")
                try:
                    yield sha1, keychain
                finally:
                    events.append("closed")

            def dependencies(executable, prefix, manifest, frameworks, arch, standalone_executables=()):
                for name in ("a.dylib", "b.dylib"):
                    (frameworks / name).write_bytes(b"library")
                return {}

            def run(args, cwd=None, env=None):
                self.assertFalse(set(os.environ).intersection(package.macos_identity.ENV_NAMES))
                if len(args) >= 2 and str(args[1]).endswith("verify-media.py"):
                    return fake_media_report(args)
                if args[:2] == ["cargo", "build"]:
                    target = args[args.index("--target") + 1]
                    out_dir = Path(env["CARGO_TARGET_DIR"]) / target / "release"
                    out_dir.mkdir(parents=True, exist_ok=True)
                    (out_dir / "iris").write_bytes(b"host")
                    (out_dir / "iris-pdf-worker").write_bytes(b"pdf-worker")
                elif args[:2] == ["codesign", "--force"]:
                    signed.append(args)
                elif args[:3] == ["codesign", "--display", "--entitlements"]:
                    return entitlements
                elif args[0] == "ditto" or args[:2] == ["hdiutil", "convert"]:
                    args[-1].write_bytes(b"distribution")
                return ""

            def invoke(output, *phase, material=None):
                argv = ["package.py", "--sdk", str(sdk), "--output", str(output), "--version", "0.0.14",
                        "--mode", "local", *phase]
                with patch.dict(os.environ, material or {}, clear=True), patch.object(sys, "argv", argv):
                    package.main()

            with (patch.object(package, "ROOT", root), patch.object(package._media, "LOCK", lock_path),
                  patch.object(sys, "platform", "darwin"), patch.object(package, "run", side_effect=run),
                  patch.object(package.subprocess, "run", side_effect=self._fake_cargo_subprocess),
                  patch.object(package, "verify_official_plugins"), patch.object(package, "mac_dependencies", dependencies),
                  patch.object(identity_type, "signer", signer),
                  patch.object(package.macos_identity, "verify_identity",
                               side_effect=lambda *a: events.append("verify")) as verify,
                  patch.object(package, "check_plugin_runtime", side_effect=lambda *a: events.append("smoke"))):
                invoke(dist, "--prepare-only")
                phase = ("--resume", "--package-only")
                fallback = tmp / "fallback"
                shutil.copytree(dist, fallback)
                invoke(fallback, *phase)
                self.assertEqual(events, ["smoke"])
                self.assertEqual([cmd[2:4] for cmd in signed], [["--sign", "-"]] * 5)
                with self.assertRaisesRegex(RuntimeError, "signing identity changed"):
                    invoke(fallback, *phase, material=credentials)

                events.clear()
                signed.clear()
                with (patch.object(package, "run", side_effect=RuntimeError("signing failed")),
                      self.assertRaisesRegex(RuntimeError, "signing failed")):
                    invoke(dist, *phase, material=credentials)
                self.assertEqual(events, ["open", "closed"])
                events.clear()
                invoke(dist, *phase, material=credentials)
                self.assertEqual(events, ["open", "closed", "verify", "smoke"])
                verify.assert_called_once_with(app, pin)
                self.assertEqual(
                    [cmd[-1].name for cmd in signed],
                    ["a.dylib", "b.dylib", "iris-pdf-worker", "IrisThumbnails.appex", "Iris.app"],
                )
                self.assertEqual(signed[-2][-2].name, "IrisThumbnails.entitlements")
                self.assertEqual(signed[-2][-1].parent, app / "Contents/Helpers")
                for cmd in signed:
                    self.assertEqual(cmd[2:7], ["--keychain", keychain, "--timestamp=none", "-s", sha1])
                checkpoint = dist / "package-checkpoint.json"
                state = json.loads(checkpoint.read_text(encoding="utf-8"))
                manifests = [app / "Contents/Resources/compliance/package-manifest.json",
                             *dist.glob("*.build-manifest.json")]
                self.assertEqual(len(manifests), 3)
                for path in [checkpoint, *manifests]:
                    raw = path.read_text(encoding="utf-8")
                    self.assertNotIn("test-password", raw)
                    self.assertNotIn("YWJj", raw)
                    record = state["manifest"] if path == checkpoint else json.loads(raw)
                    self.assertEqual(record["signing"], "self-signed-keychain-continuity")
                    self.assertEqual(record["signing_certificate_sha256"], pin)
                    self.assertEqual(record["notarization"], "not-requested")

                events.clear()
                invoke(dist, *phase, material=credentials)
                self.assertEqual(events, ["verify", "smoke"])
                events.clear()
                for changed in (None, {**credentials, "IRIS_MAC_CONTINUITY_SHA256": "cd" * 32}):
                    with self.assertRaisesRegex(RuntimeError, "signing identity changed"):
                        invoke(dist, *phase, material=changed)
                with (patch.object(package.macos_identity, "verify_identity", side_effect=RuntimeError("bad signature")),
                      self.assertRaisesRegex(RuntimeError, "bad signature")):
                    invoke(dist, *phase, material=credentials)
                state["manifest"]["version"] = "0.0.13"
                package.save_checkpoint(checkpoint, state)
                with self.assertRaisesRegex(RuntimeError, "manifest differs"):
                    invoke(dist, *phase, material=credentials)
                self.assertFalse(events)

    def test_defer_media_verify_and_verify_media_only_fail_closed_lifecycle(self):
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory).resolve()
            fake_root = tmp / "repo"
            fake_root.mkdir()
            lock_path, lock = self._make_fake_workspace(fake_root)
            sdk_dir = self._make_fake_sdk(tmp / "media-sdk", lock, target="macos-x86_64")
            rust_out = tmp / "rust-source"
            dist_out = tmp / "iris-dist"
            cargo_target = tmp / "cargo-target"
            commands = []
            verify_envs = []

            def fake_run(args, cwd=None, env=None):
                str_args = list(map(str, args))
                commands.append(str_args)
                if len(str_args) >= 2 and str_args[1].endswith("verify-media.py"):
                    verify_envs.append(dict(env or {}))
                    return fake_media_report(str_args)
                if str_args[:2] == ["cargo", "build"]:
                    target_idx = str_args.index("--target") + 1
                    out_dir = Path(env["CARGO_TARGET_DIR"]) / str_args[target_idx] / "release"
                    out_dir.mkdir(parents=True, exist_ok=True)
                    (out_dir / "iris").write_bytes(b"fake-iris-x86_64")
                    (out_dir / "iris-pdf-worker").write_bytes(b"fake-pdf-worker-x86_64")
                return ""

            clean_env = {k: v for k, v in os.environ.items() if k not in package.SIGNING_ENV}
            clean_env["CARGO_TARGET_DIR"] = str(cargo_target)

            with patch.dict(os.environ, clean_env, clear=True), \
                 patch.object(package, "ROOT", fake_root), \
                 patch.object(package._media, "LOCK", lock_path), \
                 patch.object(sys, "platform", "darwin"), \
                 patch.object(package, "run", side_effect=fake_run), \
                 patch.object(package, "verify_official_plugins"), \
                 patch.object(package.subprocess, "run", side_effect=self._fake_cargo_subprocess):

                def invoke(argv):
                    with patch.object(sys, "argv", argv):
                        package.main()

                # 0. Reject --defer-media-verify without --prepare-only and --verify-media-only without --resume.
                for bad_argv in (
                    ["package.py", "--sdk", str(sdk_dir), "--output", str(tmp / "b1"), "--version", "0.0.14", "--mode", "local", "--defer-media-verify"],
                    ["package.py", "--sdk", str(sdk_dir), "--output", str(tmp / "b2"), "--version", "0.0.14", "--mode", "release", "--resume", "--package-only", "--defer-media-verify"],
                    ["package.py", "--output", str(tmp / "b3"), "--version", "0.0.14", "--prepare-rust-only", "--defer-media-verify"],
                    ["package.py", "--sdk", str(sdk_dir), "--output", str(tmp / "b4"), "--version", "0.0.14", "--mode", "release", "--verify-media-only"],
                    ["package.py", "--sdk", str(sdk_dir), "--output", str(tmp / "b5"), "--version", "0.0.14", "--mode", "release", "--resume", "--verify-media-only", "--reuse-rust", str(rust_out)],
                ):
                    with contextlib.redirect_stderr(io.StringIO()):
                        with self.assertRaises(SystemExit) as ctx:
                            invoke(bad_argv)
                        self.assertEqual(ctx.exception.code, 2)

                # 1. Prepare shared Rust source once; verify it cannot be misused as a --package-only checkpoint.
                invoke(["package.py", "--output", str(rust_out), "--version", "0.0.14", "--mode", "release", "--prepare-rust-only"])
                with contextlib.redirect_stderr(io.StringIO()):
                    with self.assertRaises(SystemExit) as ctx:
                        invoke([
                            "package.py", "--sdk", str(sdk_dir), "--output", str(rust_out),
                            "--version", "0.0.14", "--mode", "release", "--resume", "--package-only",
                        ])
                    self.assertEqual(ctx.exception.code, 2)

                # 2. Cross-compile macos-x86_64 with --prepare-only --reuse-rust --defer-media-verify.
                commands.clear()
                invoke([
                    "package.py", "--sdk", str(sdk_dir), "--output", str(dist_out),
                    "--version", "0.0.14", "--mode", "release",
                    "--prepare-only", "--reuse-rust", str(rust_out), "--defer-media-verify",
                ])
                self.assertFalse(verify_envs, "verify-media.py must NOT run during --defer-media-verify")
                self.assertFalse((dist_out / "media-runtime-verification.json").exists())
                cp = json.loads((dist_out / "package-checkpoint.json").read_text(encoding="utf-8"))
                self.assertNotIn("runtime_verification", cp)
                self.assertTrue(cp.get("prepared"))
                self.assertTrue(cp.get("build"))
                self.assertTrue(cp.get("license_gate"))
                self.assertTrue(any(cmd[:2] == ["cargo", "build"] and "x86_64-apple-darwin" in cmd for cmd in commands))

                # 3. Fail-closed: --package-only --resume MUST refuse before --verify-media-only runs.
                pkg_argv = [
                    "package.py", "--sdk", str(sdk_dir), "--output", str(dist_out),
                    "--version", "0.0.14", "--mode", "release", "--resume", "--package-only",
                ]
                with self.assertRaisesRegex(RuntimeError, "media runtime verification is missing"):
                    invoke(pkg_argv)
                # Planting an unrecorded evidence file still fails closed.
                rogue_evidence = dist_out / "media-runtime-verification.json"
                rogue_evidence.write_text('{"forged": true}\n', encoding="utf-8")
                with self.assertRaisesRegex(RuntimeError, "media runtime verification is missing"):
                    invoke(pkg_argv)
                rogue_evidence.unlink()

                # 4. Fail-closed: --verify-media-only MUST refuse if ANY signing credential is in env.
                verify_argv = [
                    "package.py", "--sdk", str(sdk_dir), "--output", str(dist_out),
                    "--version", "0.0.14", "--mode", "release", "--resume", "--verify-media-only",
                ]
                with patch.dict(os.environ, {"IRIS_MAC_SIGN_IDENTITY": "Developer ID Application: Test"}):
                    with self.assertRaisesRegex(RuntimeError, "signing credentials present"):
                        invoke(verify_argv)
                self.assertFalse(verify_envs)

                # 5. Fail-closed: tampered unsigned binary is rejected before running verify-media.py.
                built_bin = dist_out / "unsigned/iris"
                orig_bin = built_bin.read_bytes()
                built_bin.write_bytes(b"tampered")
                with self.assertRaisesRegex(RuntimeError, "unsigned application changed"):
                    invoke(verify_argv)
                self.assertFalse(verify_envs)
                built_bin.write_bytes(orig_bin)

                # 6. Happy path: run --verify-media-only --resume with zero signing env.
                commands.clear()
                invoke(verify_argv)
                self.assertEqual(len(verify_envs), 1)
                for key in package.SIGNING_ENV:
                    self.assertNotIn(key, verify_envs[0])
                self.assertEqual(verify_envs[0]["DYLD_LIBRARY_PATH"], str(sdk_dir / "prefix/lib"))
                self.assertFalse(any(cmd[:2] == ["cargo", "build"] for cmd in commands))
                evidence_path = dist_out / "media-runtime-verification.json"
                self.assertTrue(evidence_path.is_file())
                self.assertEqual(json.loads(evidence_path.read_text(encoding="utf-8"))["avs3"]["video-format"], "avs3")
                cp_after = json.loads((dist_out / "package-checkpoint.json").read_text(encoding="utf-8"))
                self.assertEqual(cp_after["runtime_verification"], package.sha(evidence_path))

                # 7. Idempotent re-run does not re-invoke verify-media.py; tampering fails closed in both phases.
                invoke(verify_argv)
                self.assertEqual(len(verify_envs), 1)
                orig_evidence = evidence_path.read_bytes()
                evidence_path.write_bytes(b'{"tampered": true}\n')
                with self.assertRaisesRegex(RuntimeError, "media runtime verification changed"):
                    invoke(verify_argv)
                with self.assertRaisesRegex(RuntimeError, "media runtime verification changed"):
                    invoke(pkg_argv)
                evidence_path.write_bytes(orig_evidence)

                # 8. With valid runtime_verification, --package-only passes verification gates and reaches signing env check.
                with self.assertRaisesRegex(RuntimeError, "Signed release requires IRIS_MAC_SIGN_IDENTITY"):
                    invoke(pkg_argv)

    def test_defer_rust_source_and_finalize_unsigned_fail_closed_lifecycle(self):
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory).resolve()
            fake_root = tmp / "repo"
            fake_root.mkdir()
            lock_path, lock = self._make_fake_workspace(fake_root)
            sdk_dir = self._make_fake_sdk(tmp / "media-sdk", lock, target="macos-x86_64")
            rust_out = tmp / "rust-source"
            dist_out = tmp / "iris-dist"
            cargo_target = tmp / "cargo-target"
            commands = []
            verify_envs = []

            def fake_run(args, cwd=None, env=None):
                str_args = list(map(str, args))
                commands.append(str_args)
                if len(str_args) >= 2 and str_args[1].endswith("verify-media.py"):
                    verify_envs.append(dict(env or {}))
                    return fake_media_report(str_args)
                if str_args[:2] == ["cargo", "build"]:
                    target_idx = str_args.index("--target") + 1
                    out_dir = Path(env["CARGO_TARGET_DIR"]) / str_args[target_idx] / "release"
                    out_dir.mkdir(parents=True, exist_ok=True)
                    (out_dir / "iris").write_bytes(b"fake-iris-x86_64")
                    (out_dir / "iris-pdf-worker").write_bytes(b"fake-pdf-worker-x86_64")
                return ""

            clean_env = {k: v for k, v in os.environ.items() if k not in package.SIGNING_ENV}
            clean_env["CARGO_TARGET_DIR"] = str(cargo_target)

            with patch.dict(os.environ, clean_env, clear=True), \
                 patch.object(package, "ROOT", fake_root), \
                 patch.object(package._media, "LOCK", lock_path), \
                 patch.object(sys, "platform", "darwin"), \
                 patch.object(package, "run", side_effect=fake_run), \
                 patch.object(package, "verify_official_plugins"), \
                 patch.object(package.subprocess, "run", side_effect=self._fake_cargo_subprocess):

                def invoke(argv):
                    with patch.object(sys, "argv", argv):
                        package.main()

                # Reject invalid CLI combinations.
                for bad_argv in (
                    ["package.py", "--sdk", str(sdk_dir), "--output", str(tmp / "r1"), "--version", "0.0.14", "--mode", "local", "--defer-rust-source"],
                    ["package.py", "--sdk", str(sdk_dir), "--output", str(tmp / "r2"), "--version", "0.0.14", "--mode", "release", "--prepare-only", "--defer-rust-source", "--reuse-rust", str(rust_out)],
                    ["package.py", "--sdk", str(sdk_dir), "--output", str(tmp / "r3"), "--version", "0.0.14", "--mode", "release", "--finalize-unsigned"],
                ):
                    with contextlib.redirect_stderr(io.StringIO()):
                        with self.assertRaises(SystemExit) as ctx:
                            invoke(bad_argv)
                        self.assertEqual(ctx.exception.code, 2)

                # 1. Shared rust-source runs in parallel (runs cargo deny + cargo vendor once).
                invoke(["package.py", "--output", str(rust_out), "--version", "0.0.14", "--mode", "release", "--prepare-rust-only"])

                # 2. Target compile runs with --prepare-only --defer-rust-source --defer-media-verify (zero cargo-deny, zero vendor).
                commands.clear()
                invoke([
                    "package.py", "--sdk", str(sdk_dir), "--output", str(dist_out),
                    "--version", "0.0.14", "--mode", "release",
                    "--prepare-only", "--defer-rust-source", "--defer-media-verify",
                ])
                self.assertFalse(any(cmd[:2] == ["cargo", "deny"] for cmd in commands))
                self.assertFalse(verify_envs)
                self.assertFalse((dist_out / "unsigned/source/rust-corresponding-source.tar.gz").exists())
                cp = json.loads((dist_out / "package-checkpoint.json").read_text(encoding="utf-8"))
                self.assertTrue(cp.get("rust_source_deferred"))
                self.assertNotIn("license_gate", cp)

                # 3. Both --package-only and --verify-media-only must refuse while rust_source_deferred is set.
                pkg_argv = [
                    "package.py", "--sdk", str(sdk_dir), "--output", str(dist_out),
                    "--version", "0.0.14", "--mode", "release", "--resume", "--package-only",
                ]
                for blocked_argv in (
                    pkg_argv,
                    ["package.py", "--sdk", str(sdk_dir), "--output", str(dist_out), "--version", "0.0.14", "--mode", "release", "--resume", "--verify-media-only"],
                ):
                    with contextlib.redirect_stderr(io.StringIO()):
                        with self.assertRaises(SystemExit) as ctx:
                            invoke(blocked_argv)
                        self.assertEqual(ctx.exception.code, 2)

                # 4. --finalize-unsigned must refuse when signing credentials are present or when --reuse-rust is omitted.
                finalize_argv = [
                    "package.py", "--sdk", str(sdk_dir), "--output", str(dist_out),
                    "--version", "0.0.14", "--mode", "release", "--resume", "--finalize-unsigned",
                    "--reuse-rust", str(rust_out),
                ]
                with patch.dict(os.environ, {"IRIS_WINDOWS_PFX_PASSWORD": "secret"}):
                    with self.assertRaisesRegex(RuntimeError, "signing credentials present"):
                        invoke(finalize_argv)
                with self.assertRaisesRegex(RuntimeError, "Deferred Rust source is missing"):
                    invoke(finalize_argv[:-2])

                # 5. Happy path: --finalize-unsigned verifies & merges rust-source and runs deferred verify-media.py.
                commands.clear()
                verify_envs.clear()
                invoke(finalize_argv)
                self.assertEqual(len(verify_envs), 1)
                self.assertFalse(any(cmd[:2] == ["cargo", "build"] for cmd in commands))
                self.assertFalse(any(cmd[:2] == ["cargo", "deny"] for cmd in commands))
                self.assertTrue((dist_out / "unsigned/source/rust-corresponding-source.tar.gz").is_file())
                self.assertTrue((dist_out / "media-runtime-verification.json").is_file())
                cp_done = json.loads((dist_out / "package-checkpoint.json").read_text(encoding="utf-8"))
                self.assertNotIn("rust_source_deferred", cp_done)
                self.assertTrue(cp_done.get("license_gate"))
                self.assertTrue(cp_done.get("rust_notices"))
                self.assertTrue(cp_done.get("rust_source"))
                self.assertTrue(cp_done.get("runtime_verification"))

                # 6. Idempotent re-run does not re-run verify-media.py, and --package-only now passes all preparation gates.
                invoke(finalize_argv)
                self.assertEqual(len(verify_envs), 1)
                with self.assertRaisesRegex(RuntimeError, "Signed release requires IRIS_MAC_SIGN_IDENTITY"):
                    invoke(pkg_argv)

    def test_ci_deps_hash_ignores_workspace_version_bumps_and_tracks_external_deps(self):
        script = RELEASE_DIR.parent / "ci-deps-hash.py"
        spec = spec_from_file_location("ci_deps_hash", script)
        mod = module_from_spec(spec)
        spec.loader.exec_module(mod)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            (root / "rust-toolchain.toml").write_text('[toolchain]\nchannel = "1.100.0"\n', encoding="utf-8", newline="\n")
            (root / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["crates/iris"]\n[workspace.package]\nversion = "0.0.15"\n'
                '[profile.release]\nlto = "thin"\n',
                encoding="utf-8",
                newline="\n",
            )
            (root / "Cargo.lock").write_text(
                'version = 4\n\n'
                '[[package]]\nname = "iris"\nversion = "0.0.15"\n\n'
                '[[package]]\nname = "serde"\nversion = "1.0.219"\n'
                'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
                'checksum = "aaaa"\n',
                encoding="utf-8",
                newline="\n",
            )
            (root / "crates/iris").mkdir(parents=True)
            (root / "crates/iris/Cargo.toml").write_text(
                '[package]\nname = "iris"\nversion = "0.0.15"\n[dependencies]\nserde = { version = "1", features = ["derive"] }\n',
                encoding="utf-8",
                newline="\n",
            )
            fixture = root / "crates/iris-plugin-sdk/tests/fixtures/rust"
            fixture.mkdir(parents=True)
            (fixture / "Cargo.toml").write_text(
                '[package]\nname = "iris-v2-contract-guest"\nversion = "0.0.15"\n',
                encoding="utf-8",
                newline="\n",
            )
            (fixture / "Cargo.lock").write_text(
                'version = 4\n\n[[package]]\nname = "iris-v2-contract-guest"\nversion = "0.0.15"\n\n'
                '[[package]]\nname = "itoa"\nversion = "1.0.19"\n'
                'source = "registry+https://github.com/rust-lang/crates.io-index"\nchecksum = "bbbb"\n',
                encoding="utf-8",
                newline="\n",
            )

            h1 = mod.compute_hashes(root)

            # Bumping workspace & fixture versions alone MUST keep every hash identical.
            for p in (
                root / "Cargo.toml",
                root / "Cargo.lock",
                root / "crates/iris/Cargo.toml",
                fixture / "Cargo.toml",
                fixture / "Cargo.lock",
            ):
                p.write_text(p.read_text(encoding="utf-8").replace("0.0.15", "0.0.16"), encoding="utf-8", newline="\n")
            self.assertEqual(mod.compute_hashes(root), h1)

            # Adding a feature flag in a member Cargo.toml MUST change deps_hash (without changing rust_registry_hash).
            (root / "crates/iris/Cargo.toml").write_text(
                '[package]\nname = "iris"\nversion = "0.0.16"\n[dependencies]\nserde = { version = "1", features = ["derive", "rc"] }\n',
                encoding="utf-8",
                newline="\n",
            )
            h_feat = mod.compute_hashes(root)
            self.assertNotEqual(h_feat["deps_hash"], h1["deps_hash"])
            self.assertEqual(h_feat["rust_registry_hash"], h1["rust_registry_hash"])

            # Path patches are not part of the registry graph and must not
            # invalidate the independent Wasm build when only their source changes.
            local = root / "third_party/renderer/src/lib.rs"
            local.parent.mkdir(parents=True)
            local.write_text("pub const TOP: bool = false;\n", encoding="utf-8")
            before = mod.compute_hashes(root)
            local.write_text("pub const TOP: bool = true;\n", encoding="utf-8")
            after = mod.compute_hashes(root)
            self.assertNotEqual(before.pop("deps_hash"), after.pop("deps_hash"))
            self.assertEqual(before, after)

            # Mutating an external package in Cargo.lock MUST change all hashes.
            (root / "Cargo.lock").write_text(
                (root / "Cargo.lock").read_text(encoding="utf-8").replace("1.0.219", "1.0.220"),
                encoding="utf-8",
                newline="\n",
            )
            h_ext = mod.compute_hashes(root)
            self.assertNotEqual(h_ext["deps_hash"], h_feat["deps_hash"])
            self.assertNotEqual(h_ext["wasm_deps_hash"], h1["wasm_deps_hash"])
            self.assertNotEqual(h_ext["wasm_fixtures_hash"], h1["wasm_fixtures_hash"])
            self.assertNotEqual(h_ext["rust_registry_hash"], h1["rust_registry_hash"])

            # Mutating a fixture source file MUST change wasm_fixtures_hash without changing wasm_deps_hash,
            # while unrelated host source changes leave wasm_fixtures_hash unchanged.
            contract_c = root / "crates/iris-plugin-sdk/tests/fixtures/contract.c"
            contract_c.write_text("int f(void) { return 1; }\n", encoding="utf-8", newline="\n")
            h_c1 = mod.compute_hashes(root)
            self.assertEqual(h_c1["wasm_deps_hash"], h_ext["wasm_deps_hash"])
            self.assertNotEqual(h_c1["wasm_fixtures_hash"], h_ext["wasm_fixtures_hash"])
            (root / "crates/iris/src").mkdir(parents=True, exist_ok=True)
            (root / "crates/iris/src/main.rs").write_text("fn main() {}\n", encoding="utf-8", newline="\n")
            self.assertEqual(mod.compute_hashes(root)["wasm_fixtures_hash"], h_c1["wasm_fixtures_hash"])
            contract_c.write_text("int f(void) { return 2; }\n", encoding="utf-8", newline="\n")
            h_c2 = mod.compute_hashes(root)
            self.assertNotEqual(h_c2["wasm_fixtures_hash"], h_c1["wasm_fixtures_hash"])
            # Adding .cargo/config.toml MUST also invalidate wasm_fixtures_hash (fail-closed).
            (root / ".cargo").mkdir(exist_ok=True)
            (root / ".cargo/config.toml").write_text("[build]\nrustflags = []\n", encoding="utf-8", newline="\n")
            self.assertNotEqual(mod.compute_hashes(root)["wasm_fixtures_hash"], h_c2["wasm_fixtures_hash"])

            # Real repository computes valid 64-hex hashes and writes GITHUB_OUTPUT.
            gh_out = root / "gh.out"
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(mod.main(["--github-output", str(gh_out)]), 0)
            lines = dict(line.split("=", 1) for line in gh_out.read_text(encoding="utf-8").splitlines())
            self.assertEqual(set(lines), {"deps_hash", "wasm_deps_hash", "wasm_fixtures_hash", "rust_registry_hash"})
            for digest in lines.values():
                self.assertRegex(digest, r"^[0-9a-f]{64}$")

    def test_next_desktop_checks_cannot_satisfy_the_legacy_release_gate(self):
        check = (RELEASE_DIR.parents[1] / ".github/workflows/check.yml").read_text(encoding="utf-8")
        spec = spec_from_file_location("release_gate", RELEASE_DIR / "check-release-gate.py")
        gate = module_from_spec(spec)
        spec.loader.exec_module(gate)

        # Simulate the successful push jobs using GitHub display names. M5
        # must establish new evidence before lifting the release block.
        names = []
        for job, body in re.findall(r"(?ms)^  ([\w-]+):\n(.*?)(?=^  [\w-]+:|\Z)", check.split("jobs:\n", 1)[1]):
            display = re.search(r"(?m)^    name: (.+)$", body)
            name = display[1] if display else job
            if job == "macos":
                for runner in ("macos-15", "macos-15-intel"):
                    names.append(name.replace("${{ matrix.runner }}", runner) if display else f"{job} ({runner})")
            elif job == "windows-media":
                names.append(f"{name} / build")
            else:
                names.append(name)
        jobs = [dict(name=name, id=i, run_id=123, head_sha="a" * 40, run_attempt=1,
                     status="completed", conclusion="success") for i, name in enumerate(names, 1)]
        passed, reason = gate.jobs_verdict(dict(jobs=jobs, total_count=len(jobs)), 1, run_id=123, sha="a" * 40)
        self.assertFalse(passed)
        for missing in ("macos (macos-15)", "macos (macos-15-intel)", "windows"):
            self.assertIn(f"{missing}: expected exactly once, got 0", reason)
        targets = ("Next Linux (native build)", "Next macOS (macos-15)", "Next macOS (macos-15-intel)", "Next Windows")
        for current in targets:
            self.assertEqual(names.count(current), 1, current)
        # A mixed payload must not authorize the old clients' shared latest even
        # if it also contains a complete set of successful legacy job names.
        for name in ("macos (macos-15)", "macos (macos-15-intel)", "windows"):
            jobs.append(dict(jobs[0], id=len(jobs) + 1, name=name))
        for missing in (None, *targets):
            with self.subTest(missing=missing):
                selected = [row for row in jobs if row["name"] != missing]
                passed, reason = gate.jobs_verdict(dict(jobs=selected, total_count=len(selected)), 1,
                                                   run_id=123, sha="a" * 40)
                self.assertFalse(passed)
                self.assertIn("shared latest", reason)
                if missing:
                    self.assertIn(missing, reason)

    def test_release_build_workflow_speedup_and_security_policies(self):
        root = Path(__file__).resolve().parents[1]
        workflow = (root / ".github/workflows/release-build.yml").read_text(encoding="utf-8")
        compile_wf = (root / ".github/workflows/release-compile.yml").read_text(encoding="utf-8")
        package_wf = (root / ".github/workflows/release-package.yml").read_text(encoding="utf-8")
        check_wf = (root / ".github/workflows/check.yml").read_text(encoding="utf-8")
        policy_wf = (root / ".github/workflows/release-policy.yml").read_text(encoding="utf-8")

        self.assertIn("Validate GitHub Actions workflows with pinned actionlint", policy_wf)
        self.assertIn("actionlint_1.7.12_linux_amd64.tar.gz", policy_wf)
        self.assertIn(
            "8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8",
            policy_wf,
        )
        self.assertIn('"$RUNNER_TEMP/actionlint" -color=false -shellcheck=', policy_wf)

        def job_block(text: str, name: str) -> str:
            match = re.search(rf"(?ms)^  {re.escape(name)}:\n(.*?)(?=^  [\w-]+:|\Z)", text)
            self.assertIsNotNone(match, f"Missing job {name}")
            return match.group(1)

        # Top-level CARGO_INCREMENTAL: '0'.
        header = workflow.split("jobs:\n", 1)[0]
        self.assertRegex(header, r"(?m)^  CARGO_INCREMENTAL: '0'$")

        # resolve computes external-deps cache hashes and restricts shared cache writes to refs/heads/main.
        resolve = job_block(workflow, "resolve")
        self.assertIn("scripts/ci-deps-hash.py --github-output", resolve)
        self.assertIn('if [[ "${GITHUB_REF:-}" == "refs/heads/main" ]]; then', resolve)

        # rust-source runs in parallel with compile-* and uses restore + save_cache-gated save.
        rust_source = job_block(workflow, "rust-source")
        self.assertIn("needs: resolve", rust_source)
        self.assertIn("runs-on: ubuntu-24.04", rust_source)
        self.assertIn("actions/cache/restore@0057852bfaa89a56745cba8c7296529d2fc39830", rust_source)
        self.assertIn("actions/cache/save@0057852bfaa89a56745cba8c7296529d2fc39830", rust_source)
        self.assertIn("needs.resolve.outputs.save_cache == 'true'", rust_source)
        self.assertIn("path: ~/.cargo/bin/cargo-deny\n", rust_source)
        self.assertIn("iris-cargo-deny-0.22.0-${{ runner.os }}-${{ runner.arch }}-${{ hashFiles('rust-toolchain.toml') }}", rust_source)
        self.assertIn("cargo install --force cargo-deny --version 0.22.0 --locked", rust_source)
        self.assertIn("iris-rust-source-registry-v2-${{ runner.os }}-${{ runner.arch }}-${{ needs.resolve.outputs.rust_registry_hash }}", rust_source)
        self.assertNotIn("iris-rust-source-registry-v1-", rust_source)
        self.assertIn("--prepare-rust-only", rust_source)
        self.assertIn("name: verified-rust-source", rust_source)
        self.assertIn("compression-level: 0", rust_source)
        self.assertNotIn("secrets.", rust_source)

        # Per-target compile jobs start without waiting on official-plugins or rust-source, pass zero secrets, and cross-compile macos-x86_64 on macos-15.
        for target, runner, rust, defer in (
            ("windows-x86_64", "windows-2025", "x86_64-pc-windows-msvc", "false"),
            ("macos-arm64", "macos-15", "aarch64-apple-darwin", "false"),
            ("macos-x86_64", "macos-15", "x86_64-apple-darwin", "true"),
        ):
            job = job_block(workflow, f"compile-{target}")
            self.assertIn(f"needs: [resolve, media-{target}]", job)
            self.assertNotIn("rust-source", job)
            self.assertNotIn("official-plugins", job)
            self.assertIn("uses: ./.github/workflows/release-compile.yml", job)
            self.assertIn(f"runner: {runner}", job)
            self.assertIn(f"rust: {rust}", job)
            self.assertIn(f"defer_media_verify: {defer}", job)
            self.assertNotIn("secrets", job)

        # Reusable release-compile.yml: zero secrets, zero cargo-deny, external-deps cache key, workspace prune, --defer-rust-source, --defer-official-plugins.
        self.assertNotIn("secrets", compile_wf)
        self.assertNotIn("cargo-deny", compile_wf)
        self.assertIn("CARGO_TARGET_DIR: ${{ github.workspace }}/target", compile_wf)
        self.assertIn("actions/cache/restore@0057852bfaa89a56745cba8c7296529d2fc39830", compile_wf)
        self.assertIn("actions/cache/save@0057852bfaa89a56745cba8c7296529d2fc39830", compile_wf)
        self.assertIn("iris-release-cargo-v3-${{ runner.os }}-${{ runner.arch }}-${{ inputs.rust }}-${{ hashFiles('rust-toolchain.toml') }}-${{ inputs.deps_hash }}", compile_wf)
        self.assertNotIn("iris-release-cargo-v2-", compile_wf)
        self.assertNotIn("iris-release-cargo-v1-", compile_wf)
        self.assertIn("inputs.save_cache && steps.cargo-cache.outputs.cache-hit != 'true'", compile_wf)
        self.assertIn("target/${{ inputs.rust }}/release/deps", compile_wf)
        self.assertNotIn("wasm32-unknown-unknown", compile_wf)
        for token in ('"iris"', '"iris.exe"', '"iris.pdb"', '"iris-"', '"iris_"', '"iris."', '"libiris-"', '"libiris_"'):
            self.assertIn(token, compile_wf)
        self.assertIn("--defer-rust-source", compile_wf)
        self.assertIn("--defer-official-plugins", compile_wf)
        self.assertIn("--defer-media-verify", compile_wf)
        self.assertIn("--warm-cache-only", compile_wf)
        self.assertNotIn("rust-src", compile_wf)
        self.assertIn("$env:DEFER_MEDIA_VERIFY", compile_wf)
        self.assertNotIn("macos-15-intel", compile_wf)
        # release-build.yml official-plugins shares Docker Cargo cache with check.yml (main-only save).
        rel_official = job_block(workflow, "official-plugins")
        self.assertIn("iris-official-plugins-cargo-v1-${{ runner.os }}-${{ runner.arch }}-${{ hashFiles('rust-toolchain.toml') }}-${{ needs.resolve.outputs.wasm_deps_hash }}", rel_official)
        self.assertIn("needs.resolve.outputs.save_cache == 'true'", rel_official)
        # release-package.yml caches Inno Setup and uploads compressed distributions with compression-level: 0.
        self.assertIn("iris-inno-setup-6-", package_wf)
        self.assertIn("compression-level: 0", package_wf)

        # GitHub artifact v4 rejects a second upload with the same name during a
        # workflow rerun unless the upload explicitly replaces the prior run's
        # artifact. Keep the stable names used by downstream jobs while making
        # every retryable upload idempotent.
        def assert_upload_overwrite(wf_name: str, text: str, artifact_name: str):
            lines = text.splitlines()
            upload_indices = []
            for idx, line in enumerate(lines):
                if line.strip() != f"name: {artifact_name}":
                    continue
                start = max(0, idx - 4)
                prior_upload = [
                    candidate
                    for candidate in range(start, idx)
                    if "actions/upload-artifact@" in lines[candidate]
                ]
                if prior_upload:
                    upload_indices.append((prior_upload[-1], idx))
            self.assertTrue(upload_indices, f"{wf_name} is missing artifact upload {artifact_name!r}")
            for upload_start, _name_idx in upload_indices:
                step_start = upload_start
                while step_start > 0 and not lines[step_start].lstrip(" ").startswith("- "):
                    step_start -= 1
                step_indent = len(lines[step_start]) - len(lines[step_start].lstrip(" "))
                step_end = upload_start + 1
                while step_end < len(lines):
                    cur = lines[step_end]
                    stripped = cur.strip()
                    if stripped and not stripped.startswith("#"):
                        cur_indent = len(cur) - len(cur.lstrip(" "))
                        if cur_indent <= step_indent:
                            break
                    step_end += 1
                block = "\n".join(lines[upload_start:step_end])
                self.assertRegex(
                    block,
                    r"(?m)^\s+overwrite:\s*true\s*$",
                    msg=f"{wf_name} artifact {artifact_name!r} (line {upload_start + 1}) must overwrite on rerun",
                )

        media_sdk_wf = (root / ".github/workflows/media-sdk.yml").read_text(encoding="utf-8")
        for wf_name, wf_text, artifact_name in (
            ("release-build.yml", workflow, "verified-official-plugins"),
            ("release-build.yml", workflow, "verified-rust-source"),
            ("release-compile.yml", compile_wf, "iris-unsigned-${{ inputs.target }}"),
            ("release-package.yml", package_wf, "Iris-${{ inputs.version }}-${{ inputs.target }}-${{ inputs.mode }}"),
            ("release-package.yml", package_wf, "notary-diagnostics-${{ inputs.target }}"),
            ("media-sdk.yml", media_sdk_wf, "media-sdk-${{ inputs.target }}${{ inputs.force_source_build && format('-attempt-{0}', github.run_attempt) || '' }}"),
            ("media-sdk.yml", media_sdk_wf, "media-failure-${{ inputs.target }}"),
            ("official-plugins-build.yml", (root / ".github/workflows/official-plugins-build.yml").read_text(encoding="utf-8"), "official-plugins-linux-amd64"),
            ("check.yml", check_wf, "verified-official-plugins"),
            ("check.yml", check_wf, "v2-wasm-fixtures"),
        ):
            assert_upload_overwrite(wf_name, wf_text, artifact_name)

        # Negative controls for assert_upload_overwrite (IR-123):
        # deleting overwrite: true from media-sdk-* must not match media-failure-*'s overwrite: true,
        # and an earlier duplicate upload missing overwrite: true must not be masked by a later one.
        media_sdk_missing_first_overwrite = media_sdk_wf.replace("overwrite: true", "# removed", 1)
        with self.assertRaises(AssertionError):
            assert_upload_overwrite(
                "media-sdk.yml",
                media_sdk_missing_first_overwrite,
                "media-sdk-${{ inputs.target }}${{ inputs.force_source_build && format('-attempt-{0}', github.run_attempt) || '' }}",
            )
        duplicate_upload_wf = (
            "jobs:\n"
            "  build:\n"
            "    steps:\n"
            "      - uses: actions/upload-artifact@0000000000000000000000000000000000000000\n"
            "        with:\n"
            "          name: sample-artifact\n"
            "          path: out-a\n"
            "      - uses: actions/upload-artifact@0000000000000000000000000000000000000000\n"
            "        with:\n"
            "          name: sample-artifact\n"
            "          path: out-b\n"
            "          overwrite: true\n"
        )
        with self.assertRaises(AssertionError):
            assert_upload_overwrite("dup.yml", duplicate_upload_wf, "sample-artifact")

        candidate_wf = (root / ".github/workflows/media-sdk-release.yml").read_text(encoding="utf-8")
        self.assertIn("force_source_build: true", job_block(candidate_wf, "media"))
        stage = job_block(candidate_wf, "candidate")
        self.assertIn("pattern: media-sdk-*-attempt-${{ github.run_attempt }}", stage)
        self.assertIn("media-sdk-${target}-attempt-${GITHUB_RUN_ATTEMPT}/media-sdk.tar.gz", stage)
        # Per-target media & package jobs keep native macos-15-intel, break cross-platform barriers, require official-plugins before signing, and scope signing secrets by OS.
        self.assertIn("runner: macos-15-intel", job_block(workflow, "media-macos-x86_64"))
        win_pkg = job_block(workflow, "package-windows-x86_64")
        self.assertIn("needs: [resolve, official-plugins, rust-source, media-windows-x86_64, compile-windows-x86_64]", win_pkg)
        self.assertIn("IRIS_WINDOWS_PFX_BASE64", win_pkg)
        self.assertNotIn("IRIS_MAC_", win_pkg)
        self.assertNotIn("IRIS_APPLE_", win_pkg)
        for mac_target, mac_runner in (("macos-arm64", "macos-15"), ("macos-x86_64", "macos-15-intel")):
            mac_pkg = job_block(workflow, f"package-{mac_target}")
            self.assertIn(f"needs: [resolve, official-plugins, rust-source, media-{mac_target}, compile-{mac_target}]", mac_pkg)
            self.assertIn(f"runner: {mac_runner}", mac_pkg)
            self.assertIn("IRIS_MAC_P12_BASE64", mac_pkg)
            self.assertNotIn("IRIS_WINDOWS_", mac_pkg)

        # Signing-isolation boundary: verified-official-plugins download and --finalize-unsigned --reuse-rust run strictly BEFORE importing ANY credentials.
        plugins_dl_idx = package_wf.find("name: verified-official-plugins")
        finalize_idx = package_wf.find("--finalize-unsigned --reuse-rust")
        win_import_idx = package_wf.find("Import Windows release certificate")
        mac_import_idx = package_wf.find("Import macOS Developer ID and notarization credentials")
        self.assertGreater(plugins_dl_idx, 0)
        self.assertGreater(finalize_idx, plugins_dl_idx)
        self.assertGreater(win_import_idx, finalize_idx)
        self.assertGreater(mac_import_idx, finalize_idx)
        self.assertIn("IRIS_VERIFIED_OFFICIAL_PLUGINS:", package_wf)
        for job in (win_pkg, mac_pkg):
            for line in job.splitlines():
                if "secrets.IRIS_" in line:
                    self.assertIn("needs.resolve.outputs.mode == 'release' &&", line)
        # Compatibility also runs for local candidates that cannot be published.
        community_idx = package_wf.find("Validate live community releases with the packaged application")
        sidecar_idx = package_wf.find("Verify source sidecars", community_idx)
        self.assertGreaterEqual(community_idx, 0)
        self.assertGreater(sidecar_idx, community_idx)
        community_block = package_wf[community_idx:sidecar_idx]
        self.assertIn("community_plugins.py", community_block)
        self.assertNotIn("if: inputs.mode == 'release'", community_block)
        # Per-target package upload omits the shared rust-corresponding-source tarball. Candidate assembly fetches it once.
        self.assertNotIn("rust-corresponding-source.tar.gz", package_wf)
        publish_job = job_block(workflow, "publish")
        candidate_job = job_block(workflow, "candidate")
        self.assertIn("name: verified-rust-source", candidate_job)
        self.assertIn("SHARED_RUST_SOURCE=", candidate_job)
        self.assertIn("if: needs.resolve.outputs.mode == 'release'", candidate_job)
        self.assertIn("needs: [resolve, candidate]", publish_job)
        self.assertNotIn("IRIS_UPDATE_SIGNING_KEY", publish_job)
        self.assertLess(candidate_job.index("verify_upgrade.py verify"), candidate_job.index("publish_release.py subjects"))
        self.assertLess(candidate_job.index("publish_release.py subjects"), candidate_job.index("check-release-gate.py candidate"))
        self.assertIn(
            "permissions:\n      contents: write\n      id-token: write\n      attestations: write",
            publish_job,
        )
        ordered_steps = [
            "check-release-gate.py approval",
            "check-release-gate.py checks",
            "uses: actions/attest@",
            "gh attestation verify",
            "check-release-gate.py tag",
            "publish_release.py publish",
        ]
        positions = [publish_job.index(step) for step in ordered_steps]
        self.assertEqual(positions, sorted(positions))
        self.assertIn("subject-checksums: ${{ runner.temp }}/candidate/release-subjects.txt", publish_job)
        self.assertIn("BUNDLE: ${{ steps.release-provenance.outputs.bundle-path }}", publish_job)
        self.assertIn('--bundle "$BUNDLE"', publish_job)
        self.assertIn('--source-digest "$RELEASE_SHA"', publish_job)
        self.assertIn('--signer-workflow "$GITHUB_REPOSITORY/.github/workflows/release-build.yml"', publish_job)
        self.assertIn('--verified-provenance "$RUNNER_TEMP/verified-provenance.json"', publish_job)
        self.assertNotIn("artifact-metadata: write", publish_job)

        # check.yml retains macos-15-intel (fast PR skip on ubuntu-24.04; slim native Intel runtime on main/release),
        # caches relocated LGPL prebuilt libmpv with Homebrew fallback, computes external-deps hashes, and hardens cargo-deny install.
        # M0 covers portable sessions and the new desktop startup. The legacy
        # V2 fixtures still build, but no host / photo / account verdict survives.
        self.assertIn("M5", check_wf)
        v2 = re.findall(r"python3? -B scripts/run-plugin-v2-ci\.py(.*)", check_wf)
        self.assertEqual(v2, [' --build-fixtures-only "$RUNNER_TEMP/wasm-fixtures"'])
        for old in ("photo_desktop", "photo-desktop", "test photo --workspace", "desktop_service_roundtrip",
                    "IRIS_V2_", "report --require-plugins", "iris-plugin-v2-", "steps.plugin_runtime"):
            self.assertNotIn(old, check_wf)
        linux = job_block(check_wf, "linux-headless")
        for required in ("runs-on: ubuntu-24.04", "rustup toolchain install", "rust-toolchain.toml",
                         '"cargo", "test", "--locked", "-p", package, *target', "result.check_returncode()",
                         "passed_tests(package, result.stdout)"):
            self.assertIn(required, linux)
        # A Cargo integration test links the library but does not run its unit tests.
        targets = re.findall(r"(?ms)^ +for package, \*target in (\(.+?\)):\s*$", linux)
        self.assertEqual(len(targets), 1)
        self.assertCountEqual(ast.literal_eval(targets[0]), [
            ("iris-core", "--lib"), ("iris-app", "--lib"),
            ("iris-app", "--test", "playback_headless"), ("iris-app", "--test", "queue"),
            ("iris-app", "--test", "chapters"),
        ])
        for forbidden in ("--workspace", "mpv", "media-sdk", "apps/desktop", "apt-get", "continue-on-error"):
            self.assertNotIn(forbidden, linux)
        native = job_block(check_wf, "linux-native")
        for required in ("runs-on: ubuntu-24.04", "libmpv-dev", "libxkbcommon-x11-dev", "libwayland-dev",
                         "cargo build --locked -p iris", "cargo test --locked -p iris -p iris-media -p iris-mpv",
                         "ldd target/debug/iris", "not found", "libmpv", "scripts/dev.py test playback", "--check-startup"):
            self.assertIn(required, native)
        for forbidden in ("continue-on-error", "secrets.", "media-sdk-release", "contents: write"):
            self.assertNotIn(forbidden, native)
        for desktop in ("macos", "windows"):
            job = job_block(check_wf, desktop)
            for required in ("cargo test --locked --workspace --future-incompat-report",
                             "scripts/dev.py test playback --workspace", "cargo run --locked -p iris -- --check-startup",
                             "IRIS_VERIFIED_OFFICIAL_PLUGINS:", "scripts/build-official-plugins.py --verify-embedded",
                             "cargo clippy --locked --workspace --all-targets --features iris/devtools -- -D warnings"):
                self.assertIn(required, job)
            self.assertNotIn("continue-on-error", job)
        windows = job_block(check_wf, "windows")
        self.assertLess(windows.index("cargo build --locked -p iris-updater"), windows.index("windows_dependencies("))
        # After msvc-dev-cmd, Git Bash puts its unrelated link.exe ahead of
        # the compiler. A failed native command must stop the probes too.
        startup = windows.split("      - name: Check Next desktop startup\n", 1)[1].split("\n      - ", 1)[0]
        self.assertIn("shell: pwsh", startup)
        commands = [line.strip() for line in startup.split("run: |", 1)[1].splitlines() if line.strip()]
        self.assertEqual(commands[::2], [
            "cargo run --locked -p iris -- --check-startup",
            "python -B scripts/probe_profile_maintenance.py --ordinary-bin target/debug/iris.exe",
            "python -B tests/probes/legacy_profile/verify_import.py --ordinary-bin target/debug/iris.exe",
            "python -B scripts/probe_update_preference.py --ordinary-bin target/debug/iris.exe",
        ])
        self.assertEqual(commands[1::2], ["if ($LASTEXITCODE) { exit $LASTEXITCODE }"] * 4)
        self.assertIn("macos-15-intel", check_wf)
        mac_job = job_block(check_wf, "macos")
        self.assertIn(
            "runs-on: ${{ (matrix.runner == 'macos-15-intel' && github.event_name == 'pull_request') && 'ubuntu-24.04' || matrix.runner }}",
            mac_job,
        )
        self.assertIn(
            "iris-cargo-intel-v1-${{ runner.os }}-${{ runner.arch }}-${{ hashFiles('rust-toolchain.toml') }}-${{ needs.changes.outputs.deps_hash }}",
            mac_job,
        )
        self.assertIn(
            "SKIP_NATIVE_WASM: ${{ (matrix.runner == 'macos-15-intel' || needs.changes.outputs.official_plugins_changed != 'true') && '1' || '0' }}",
            mac_job,
        )
        # A timed-out Intel build must still save its Cargo cache, but never under the complete key.
        self.assertIn("if: always() && matrix.runner == 'macos-15-intel' && steps.prune_cargo_cache.outcome == 'success'", mac_job)
        self.assertIn(
            "key: ${{ steps.cargo-cache-intel.outputs.cache-primary-key }}${{ steps.workspace_tests.outcome != 'success' && format('-partial-{0}-{1}', github.run_id, github.run_attempt) || '' }}",
            mac_job,
        )
        # Ensure PR skip only matches pull_request so push/workflow_dispatch/schedule always run native macos-15-intel.
        self.assertIn("matrix.runner == 'macos-15-intel' && github.event_name == 'pull_request'", mac_job)
        self.assertIn("matrix.runner == 'macos-15-intel' && github.event_name != 'pull_request'", mac_job)
        self.assertIn("iris-mac-test-mpv-v1-${{ runner.os }}-${{ runner.arch }}", check_wf)
        self.assertIn("--stage-test-dir", check_wf)
        self.assertIn("scripts/ci-deps-hash.py --github-output", check_wf)
        self.assertIn("scripts_only:", check_wf)
        self.assertIn("official_plugins_changed:", check_wf)
        changes_job = job_block(check_wf, "changes")
        self.assertNotIn("fetch-media-sdk", changes_job)
        self.assertNotIn("verify-media", changes_job)
        self.assertIn("EVENT_NAME: ${{ github.event_name }}", changes_job)
        self.assertIn('python3 -B scripts/ci-changes.py --event "$EVENT_NAME" --github-output "$GITHUB_OUTPUT"', changes_job)
        self.assertIn("iris-official-plugins-cargo-v1-${{ runner.os }}-${{ runner.arch }}-${{ hashFiles('rust-toolchain.toml') }}-${{ needs.changes.outputs.wasm_deps_hash }}", check_wf)
        self.assertIn("iris-v2-wasm-fixtures-bundle-v1-${{ needs.changes.outputs.wasm_fixtures_hash }}", check_wf)
        self.assertIn("iris-wasm-fixtures-v2-${{ runner.os }}-${{ runner.arch }}-${{ hashFiles('rust-toolchain.toml') }}-${{ needs.changes.outputs.wasm_deps_hash }}", check_wf)
        self.assertNotIn("iris-wasm-fixtures-v1-", check_wf)
        self.assertIn("iris-cargo-v4-${{ runner.os }}-${{ runner.arch }}-${{ hashFiles('rust-toolchain.toml') }}-${{ needs.changes.outputs.deps_hash }}", check_wf)
        win_media_job = job_block(check_wf, "windows-media")
        self.assertIn("needs: changes", win_media_job)
        self.assertIn("skip: ${{ needs.changes.outputs.docs_only == 'true' || needs.changes.outputs.scripts_only == 'true' }}", win_media_job)
        win_job = job_block(check_wf, "windows")
        self.assertNotIn("--component rustfmt", win_job)
        self.assertIn("SKIP_NATIVE_WASM: ${{ needs.changes.outputs.official_plugins_changed != 'true' && '1' || '0' }}", win_job)
        # Complete every push run and cancel only superseded PR checks.
        self.assertIn("cancel-in-progress: ${{ github.event_name == 'pull_request' }}", check_wf)
        self.assertNotIn("cancel-in-progress: ${{ github.event_name == 'pull_request' || github.event_name == 'push' }}", check_wf)
        self.assertIn("cancel-in-progress: ${{ github.event_name == 'pull_request' }}", policy_wf)
        self.assertNotIn("iris-cargo-v3-", check_wf)
        self.assertNotIn("iris-cargo-v2-", check_wf)
        for release_check_path in ("target/release/deps", "target/release/build", "target/release/.fingerprint", 'Path("target/release")'):
            self.assertIn(release_check_path, check_wf)
        self.assertIn("upload_artifact:", compile_wf)
        self.assertIn("if: inputs.upload_artifact", compile_wf)
        self.assertIn("scripts/ci-deps-hash.py", policy_wf)
        for wf_name, wf_text in (("check.yml", check_wf), ("release-policy.yml", policy_wf)):
            self.assertIn("path: ~/.cargo/bin/cargo-deny\n", wf_text, msg=wf_name)
            self.assertIn("cargo-deny --version 2>/dev/null || true", wf_text, msg=wf_name)
            self.assertIn("cargo install --force cargo-deny --version 0.22.0 --locked", wf_text, msg=wf_name)

        # Warm release Cargo caches workflow: checks refs/heads/main exact keys on ubuntu-24.04 first,
        # skips all macOS/Windows jobs when warm, and delegates missing targets to release-compile.yml.
        warm_wf = (root / ".github/workflows/release-cache-warm.yml").read_text(encoding="utf-8")
        cleanup_wf = (root / ".github/workflows/cleanup-pr-caches.yml").read_text(encoding="utf-8")

        block_scalar_re = re.compile(r"^[|>](?:[+-][1-9]?|[1-9][+-]?)?(?:\s+#.*)?$")

        def assert_no_run_expr_injection(wf_name: str, text: str):
            lines = text.splitlines()
            idx = 0
            while idx < len(lines):
                line = lines[idx]
                single = re.match(r"^(\s*)(?:-\s*)?run:\s*(.*)$", line)
                if single:
                    key_indent = len(single.group(1))
                    rhs = single.group(2).strip()
                    if block_scalar_re.fullmatch(rhs):
                        idx += 1
                        while idx < len(lines):
                            body_line = lines[idx]
                            if body_line.strip() and (len(body_line) - len(body_line.lstrip(" "))) <= key_indent:
                                break
                            self.assertNotIn("${{", body_line, msg=f"{wf_name} line {idx + 1} interpolates GitHub expression inside run:")
                            idx += 1
                        continue
                    self.assertNotIn("${{", rhs, msg=f"{wf_name} line {idx + 1} interpolates GitHub expression inside run:")
                idx += 1

        def collect_workflow_and_action_files(repo_root: Path):
            composites = {}
            actions_dir = repo_root / ".github/actions"
            for pattern in ("*/action.yml", "*/action.yaml"):
                for path in sorted(actions_dir.glob(pattern)):
                    composites[f"./{path.parent.relative_to(repo_root).as_posix()}"] = path
            workflows_dir = repo_root / ".github/workflows"
            workflow_files = [
                *workflows_dir.glob("*.yml"),
                *workflows_dir.glob("*.yaml"),
            ]
            return composites, sorted({*workflow_files, *composites.values()})

        # A local composite comes from this checkout. Its run blocks and
        # external action references carry the same requirements as the caller.
        composites, security_targets = collect_workflow_and_action_files(root)
        self.assertTrue(security_targets, "expected workflow/action files under .github/")
        for wf_path in security_targets:
            wf_name = wf_path.relative_to(root).as_posix()
            wf_text = wf_path.read_text(encoding="utf-8")
            assert_no_run_expr_injection(wf_name, wf_text)
            for uses_match in re.findall(r"(?m)^\s*(?:-\s*)?uses:\s*([^\s#]+)", wf_text):
                if uses_match.startswith("./.github/workflows/") or uses_match in composites:
                    continue
                self.assertRegex(
                    uses_match,
                    r"^[^@]+@[0-9a-f]{40}$",
                    msg=f"{wf_name} must pin action by full 40-char commit SHA: {uses_match}",
                )

        # Negative controls for YAML block scalar headers and *.yaml / action.yaml discovery (IR-123).
        for header in ("|+", ">+", "|2", "|2-", "|-2", "| # note", ">- # folded"):
            bad_block = f"      - name: test\n        run: {header}\n          echo \"${{{{ github.event.issue.title }}}}\"\n"
            with self.subTest(header=header), self.assertRaises(AssertionError):
                assert_no_run_expr_injection("synthetic.yaml", bad_block)
        bad_list_run = "      - run: |\n        echo \"${{ github.event.issue.title }}\"\n"
        with self.assertRaises(AssertionError):
            assert_no_run_expr_injection("synthetic.yaml", bad_list_run)
        with tempfile.TemporaryDirectory() as tmp_gh:
            gh_root = Path(tmp_gh)
            (gh_root / ".github/workflows").mkdir(parents=True)
            (gh_root / ".github/actions/sample").mkdir(parents=True)
            yaml_wf = gh_root / ".github/workflows/extra.yaml"
            yaml_action = gh_root / ".github/actions/sample/action.yaml"
            yaml_wf.write_text("name: extra\n", encoding="utf-8")
            yaml_action.write_text("name: sample\n", encoding="utf-8")
            found_composites, found_files = collect_workflow_and_action_files(gh_root)
            self.assertIn("./.github/actions/sample", found_composites)
            self.assertEqual(found_files, [yaml_action, yaml_wf])

        self.assertIn("branches: [main]", warm_wf)
        self.assertIn("workflow_dispatch:", warm_wf)
        self.assertIn("cancel-in-progress: false", warm_wf)
        self.assertNotIn("secrets", warm_wf)
        self.assertNotIn(": write", warm_wf)
        warm_check = job_block(warm_wf, "check")
        self.assertIn("runs-on: ubuntu-24.04", warm_check)
        self.assertIn("actions: read", warm_check)
        self.assertIn("scripts/ci-deps-hash.py --github-output", warm_check)
        self.assertIn('if ref != "refs/heads/main":', warm_check)
        self.assertIn("stdout=subprocess.PIPE", warm_check)
        self.assertNotIn("capture_output=True", warm_check)
        for expected_key in (
            "iris-release-cargo-v3-Windows-X64-x86_64-pc-windows-msvc-{toolchain_hash}-{deps_hash}",
            "iris-release-cargo-v3-macOS-ARM64-aarch64-apple-darwin-{toolchain_hash}-{deps_hash}",
            "iris-release-cargo-v3-macOS-ARM64-x86_64-apple-darwin-{toolchain_hash}-{deps_hash}",
        ):
            self.assertIn(expected_key, warm_check)
        for target, out_flag, media_runner, compile_runner, rust, defer in (
            ("windows-x86_64", "warm_windows_x86_64", "ubuntu-24.04", "windows-2025", "x86_64-pc-windows-msvc", "false"),
            ("macos-arm64", "warm_macos_arm64", "macos-15", "macos-15", "aarch64-apple-darwin", "false"),
            ("macos-x86_64", "warm_macos_x86_64", "macos-15-intel", "macos-15", "x86_64-apple-darwin", "true"),
        ):
            mjob = job_block(warm_wf, f"media-{target}")
            self.assertIn(f"if: needs.check.outputs.{out_flag} == 'true'", mjob)
            self.assertIn("uses: ./.github/workflows/media-sdk.yml", mjob)
            self.assertIn(f"runner: {media_runner}", mjob)
            wjob = job_block(warm_wf, f"warm-{target}")
            self.assertIn(f"if: needs.check.outputs.{out_flag} == 'true'", wjob)
            self.assertIn("uses: ./.github/workflows/release-compile.yml", wjob)
            self.assertIn(f"runner: {compile_runner}", wjob)
            self.assertIn(f"rust: {rust}", wjob)
            self.assertIn(f"defer_media_verify: {defer}", wjob)
            self.assertIn("save_cache: true", wjob)
            self.assertIn("upload_artifact: false", wjob)

        # PR cache cleanup workflow: deletes ONLY refs/pull/<N>/merge on PR close with minimal permissions.
        self.assertIn("pull_request:", cleanup_wf)
        self.assertIn("types: [closed]", cleanup_wf)
        self.assertIn("actions: write", cleanup_wf)
        self.assertNotIn("contents: write", cleanup_wf)
        self.assertNotIn("refs/heads/main", cleanup_wf)
        self.assertIn('TARGET_REF="refs/pull/${PR_NUMBER}/merge"', cleanup_wf)
        self.assertIn('if [[ "$cache_ref" != "$TARGET_REF"', cleanup_wf)
        self.assertIn("--method DELETE", cleanup_wf)

        # Manual canonical linux/amd64 official plugin builder: workflow_dispatch only, read-only, zero secrets.
        official_build_wf = (root / ".github/workflows/official-plugins-build.yml").read_text(encoding="utf-8")
        self.assertIn("workflow_dispatch:", official_build_wf)
        self.assertNotIn("pull_request:", official_build_wf)
        self.assertNotIn("push:", official_build_wf)
        self.assertNotIn("secrets", official_build_wf)
        self.assertNotIn(": write", official_build_wf)
        self.assertIn("scripts/build-official-plugins.py --container --output", official_build_wf)
        self.assertIn("scripts/build-official-plugins.py --check --output", official_build_wf)
        self.assertIn("actions/cache/restore@0057852bfaa89a56745cba8c7296529d2fc39830", official_build_wf)
        self.assertNotIn("actions/cache/save@", official_build_wf)

    def test_check_project_run_python_unit_suite_emits_captured_output_on_failure(self):
        err_buf = io.StringIO()
        failing = subprocess.CompletedProcess(
            args=[sys.executable, "-B", "-m", "unittest", "scripts/fake_suite.py"],
            returncode=1,
            stdout="FAIL: test_demo\nAssertionError: boom\n",
        )
        with patch.object(check_project.subprocess, "run", return_value=failing), \
             contextlib.redirect_stderr(err_buf):
            with self.assertRaises(subprocess.CalledProcessError) as ctx:
                check_project.run_python_unit_suite("scripts/fake_suite.py")
        self.assertEqual(ctx.exception.returncode, 1)
        self.assertIn("AssertionError: boom", ctx.exception.output)
        emitted = err_buf.getvalue()
        self.assertIn("scripts/fake_suite.py failed (exit=1)", emitted)
        self.assertIn("AssertionError: boom", emitted)

    def test_run_plugin_v2_ci_skip_native_official_fails_closed_without_verified_dir(self):
        script = Path(__file__).resolve().with_name("run-plugin-v2-ci.py")
        env = {
            k: v
            for k, v in os.environ.items()
            if k not in ("IRIS_VERIFIED_OFFICIAL_PLUGINS", "IRIS_V2_PREBUILT_FIXTURES", "IRIS_V2_REUSE_WORKSPACE_TESTS")
        }
        env["IRIS_V2_SKIP_NATIVE_OFFICIAL_BUILD"] = "1"
        # A new run invalidates old success receipts. Never touch the developer's target/.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts/release").mkdir(parents=True)
            for name in (script.name, "rust_tests.py", "run_evidence.py", "release/plugin_runtime.py"):
                shutil.copyfile(script.parent / name, root / "scripts" / name)
            env = {key: value for key, value in env.items() if not key.startswith(("GIT_", "GITHUB_"))}
            env["GIT_CONFIG_GLOBAL"] = os.devnull
            subprocess.run(["git", "init", "-q"], cwd=root, env=env, check=True)
            subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                            "commit", "-qm", "fixture", "--allow-empty"], cwd=root, env=env, check=True)
            receipts = root / "target/v2-ci"
            receipts.mkdir(parents=True)
            for name in ("jit-smoke", "ignored-tests"):
                for suffix in (".json", ".evidence.json"):
                    (receipts / (name + suffix)).write_text('{"status": "stale"}')
            proc = subprocess.run(
                [sys.executable, "-B", str(root / "scripts" / script.name)],
                cwd=root,
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                check=False,
            )
            self.assertEqual({p.name for p in receipts.iterdir()},
                             {"jit-smoke.evidence.json", "ignored-tests.evidence.json"})
            for path in receipts.iterdir():
                self.assertEqual(json.loads(path.read_bytes())["status"], "failed")
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("IRIS_V2_SKIP_NATIVE_OFFICIAL_BUILD=1 requires", proc.stderr)

    def test_defer_official_plugins_fail_closed_lifecycle(self):
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory).resolve()
            fake_root = tmp / "repo"
            fake_root.mkdir()
            lock_path, lock = self._make_fake_workspace(fake_root)
            sdk_dir = self._make_fake_sdk(tmp / "media-sdk", lock, target="macos-arm64")
            rust_out = tmp / "rust-source"
            dist_out = tmp / "iris-dist"
            cargo_target = tmp / "cargo-target"
            plugin_verify_calls = []

            def fake_run(args, cwd=None, env=None):
                str_args = list(map(str, args))
                if len(str_args) >= 2 and str_args[1].endswith("verify-media.py"):
                    return fake_media_report(str_args)
                if str_args[:2] == ["cargo", "build"]:
                    target_idx = str_args.index("--target") + 1
                    out_dir = Path(env["CARGO_TARGET_DIR"]) / str_args[target_idx] / "release"
                    out_dir.mkdir(parents=True, exist_ok=True)
                    (out_dir / "iris").write_bytes(b"fake-iris-arm64")
                    (out_dir / "iris-pdf-worker").write_bytes(b"fake-pdf-worker-arm64")
                return ""

            def fake_verify_plugins(env, output=None, *, no_build=False):
                plugin_verify_calls.append((dict(env), no_build))

            clean_env = {
                k: v for k, v in os.environ.items()
                if k not in package.SIGNING_ENV and k != "IRIS_VERIFIED_OFFICIAL_PLUGINS"
            }
            clean_env["CARGO_TARGET_DIR"] = str(cargo_target)

            with patch.dict(os.environ, clean_env, clear=True), \
                 patch.object(package, "ROOT", fake_root), \
                 patch.object(package._media, "LOCK", lock_path), \
                 patch.object(sys, "platform", "darwin"), \
                 patch.object(package, "run", side_effect=fake_run), \
                 patch.object(package, "verify_official_plugins", side_effect=fake_verify_plugins), \
                 patch.object(package.subprocess, "run", side_effect=self._fake_cargo_subprocess):

                def invoke(argv):
                    with patch.object(sys, "argv", argv):
                        package.main()

                # Reject --defer-official-plugins without --prepare-only.
                with contextlib.redirect_stderr(io.StringIO()):
                    with self.assertRaises(SystemExit) as ctx:
                        invoke([
                            "package.py", "--sdk", str(sdk_dir), "--output", str(tmp / "bad"),
                            "--version", "0.0.14", "--mode", "local", "--defer-official-plugins",
                        ])
                    self.assertEqual(ctx.exception.code, 2)

                invoke(["package.py", "--output", str(rust_out), "--version", "0.0.14", "--mode", "release", "--prepare-rust-only"])
                invoke([
                    "package.py", "--sdk", str(sdk_dir), "--output", str(dist_out),
                    "--version", "0.0.14", "--mode", "release",
                    "--prepare-only", "--defer-rust-source", "--defer-official-plugins",
                ])
                self.assertEqual(plugin_verify_calls, [], "compile phase must skip verify_official_plugins when deferred")
                cp = json.loads((dist_out / "package-checkpoint.json").read_text(encoding="utf-8"))
                self.assertTrue(cp.get("official_plugins_deferred"))

                # Fail-closed: --package-only refuses while official_plugins_deferred is set.
                with contextlib.redirect_stderr(io.StringIO()):
                    with self.assertRaises(SystemExit) as ctx:
                        invoke([
                            "package.py", "--sdk", str(sdk_dir), "--output", str(dist_out),
                            "--version", "0.0.14", "--mode", "release", "--resume", "--package-only",
                        ])
                    self.assertEqual(ctx.exception.code, 2)

                # Fail-closed: --finalize-unsigned refuses without IRIS_VERIFIED_OFFICIAL_PLUGINS.
                finalize_argv = [
                    "package.py", "--sdk", str(sdk_dir), "--output", str(dist_out),
                    "--version", "0.0.14", "--mode", "release",
                    "--resume", "--finalize-unsigned", "--reuse-rust", str(rust_out),
                ]
                with self.assertRaisesRegex(RuntimeError, "IRIS_VERIFIED_OFFICIAL_PLUGINS"):
                    invoke(finalize_argv)
                self.assertEqual(plugin_verify_calls, [])

                # Happy path: --finalize-unsigned verifies canonical plugins with no_build=True and clears flag.
                verified_dir = tmp / "verified-official-plugins"
                verified_dir.mkdir()
                with patch.dict(os.environ, {"IRIS_VERIFIED_OFFICIAL_PLUGINS": str(verified_dir)}):
                    invoke(finalize_argv)
                self.assertEqual(len(plugin_verify_calls), 1)
                called_env, called_no_build = plugin_verify_calls[0]
                self.assertTrue(called_no_build)
                self.assertEqual(called_env["IRIS_VERIFIED_OFFICIAL_PLUGINS"], str(verified_dir))
                for secret_key in package.SIGNING_ENV:
                    self.assertNotIn(secret_key, called_env)
                cp_after = json.loads((dist_out / "package-checkpoint.json").read_text(encoding="utf-8"))
                self.assertNotIn("official_plugins_deferred", cp_after)

                # The resume checkpoint protects the payload, not a loose smoke receipt.
                stage = dist_out / "stage"
                payload = stage / "Iris.app"
                payload.mkdir(parents=True)
                (payload / "iris").write_bytes(b"staged")
                cp_after.update(payload=package.tree_hashes(stage), manifest={})
                package.save_checkpoint(dist_out / "package-checkpoint.json", cp_after)
                (dist_out / "plugin-runtime-check.json").write_text('{"status":"ok"}', encoding="utf-8")
                with (patch.dict(os.environ, {k: "fixture" for k in package.SIGNING_ENV[3:5]}),
                      patch.object(package, "check_plugin_runtime", side_effect=RuntimeError("smoke failed")) as smoke,
                      self.assertRaisesRegex(RuntimeError, "smoke failed")):
                    invoke([
                        "package.py", "--sdk", str(sdk_dir), "--output", str(dist_out),
                        "--version", "0.0.14", "--mode", "release", "--resume", "--package-only",
                    ])
                smoke.assert_called_once_with(payload, False, dist_out)

    def test_photo_desktop_build_enables_the_isolated_transfer_controls_only_on_request(self):
        ordinary = ["cargo", "build", "--locked", "-p", "iris"]
        self.assertEqual(run_plugin_v2_ci.iris_build_command({}), ordinary)
        self.assertEqual(run_plugin_v2_ci.iris_build_command({"IRIS_PHOTO_DESKTOP": "0"}), ordinary)
        self.assertEqual(run_plugin_v2_ci.iris_build_command({"IRIS_PHOTO_DESKTOP": "1"}),
                         ordinary + ["--features", "iris/devtools"])

    def test_run_workspace_v2_tests_overlaps_iris_build_and_fails_closed(self):
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory).resolve()
            official_dir = tmp / "target/plugin-v2/official"
            official_dir.mkdir(parents=True)
            (official_dir / "iris.guides.irisplugin").write_bytes(b"g")
            (official_dir / "iris.webdav.irisplugin").write_bytes(b"w")
            (tmp / "crates/iris-plugin-host").mkdir(parents=True)

            fake_bins = {("iris-plugin-host", name): tmp / f"bin-{name}" for name in run_plugin_v2_ci.PLUGIN_SUITES}
            seen_labels = []

            def fake_exec(label, cmd, cwd, env):
                seen_labels.append((label, cmd))
                rc = 1 if label == "plugin_v2_official" else 0
                return label, cmd, subprocess.CompletedProcess(cmd, rc, stdout=f"out:{label}\n")

            with patch.object(run_plugin_v2_ci, "ROOT", tmp), \
                 patch.object(run_plugin_v2_ci, "resolve_workspace_test_executables", return_value=fake_bins), \
                 patch.object(run_plugin_v2_ci, "_run_buffered_command", side_effect=fake_exec), \
                 contextlib.redirect_stdout(io.StringIO()):
                with self.assertRaises(subprocess.CalledProcessError) as ctx:
                    run_plugin_v2_ci.run_workspace_v2_tests(
                        {"PATH": ""},
                        tmp / "c.wasm",
                        tmp / "r.wasm",
                        tmp / "examples",
                        build_iris_binary=True,
                    )
                self.assertEqual(ctx.exception.returncode, 1)

            labels = {label for label, _ in seen_labels}
            self.assertEqual(
                labels,
                {
                    "cargo build -p iris",
                    "lib",
                    "plugin_v2_contracts",
                    "plugin_v2_read_memory",
                    "plugin_v2_official",
                    "plugin_v2_examples",
                },
            )

    def test_strip_rust_regex_scanner_handles_comments_raw_strings_and_char_edge_cases(self):
        src = (
            'fn f<\'a>(x: &\'a str) {\n'
            '    let a = "/* not comment */ \\" // still string";\n'
            '    let b = r##"raw \\"# still /* not */"##;\n'
            '    let c = br"byte raw // ok";\n'
            '    let d = cr##"c raw "# ok"##;\n'
            '    let e = \'\\\'\';\n'
            '    let g = \'z\';\n'
            '    let h = b/*comment*/r"raw after comment";\n'
            '    /* outer /* nested\nstill nested */ end */ let ok = 1; // tail\n'
            '}\n'
        )
        no_comments = check_project.strip_comments(src)
        self.assertIn('r##"raw \\"# still /* not */"##', no_comments)
        self.assertIn('br"byte raw // ok"', no_comments)
        self.assertIn('cr##"c raw "# ok"##', no_comments)
        self.assertIn("let ok = 1;", no_comments)
        self.assertNotIn("nested", no_comments)
        self.assertNotIn("tail", no_comments)

        no_lits = check_project.strip_comments_and_literals(src)
        self.assertNotIn("still string", no_lits)
        self.assertNotIn("byte raw", no_lits)
        self.assertIn("let e = 'x';", no_lits)
        self.assertIn("let g = 'x';", no_lits)
        self.assertIn('let h = b"";', no_lits)
        self.assertEqual(src.count("\n"), no_lits.count("\n"))

        # Tricky char-literal edge cases: backslash before newline must not consume quote;
        # trailing '\\' at true EOF (`\Z`) does, while trailing "'\\'\n" before newline must NOT.
        self.assertEqual(check_project.strip_comments_and_literals("'\\'\n'"), "'\\'\n'")
        self.assertEqual(check_project.strip_comments_and_literals("'\\'\n"), "'\\'\n")
        self.assertEqual(check_project.strip_comments_and_literals("'\\'"), "'x'")

    def test_build_delta_swar_bytewise_arithmetic_matches_reference_across_chunk_boundaries(self):
        spec = spec_from_file_location("build_delta_swar_test", RELEASE_DIR / "build-delta.py")
        delta_mod = module_from_spec(spec)
        spec.loader.exec_module(delta_mod)

        all_a = bytes(i for i in range(256) for _ in range(256))
        all_b = bytes(j for _ in range(256) for j in range(256))
        self.assertEqual(
            delta_mod._bytes_sub_mod256(all_a, all_b),
            bytes((a - b) & 0xFF for a, b in zip(all_a, all_b)),
        )
        self.assertEqual(
            delta_mod._bytes_add_mod256(all_a, all_b),
            bytes((a + b) & 0xFF for a, b in zip(all_a, all_b)),
        )
        for length in (0, 1, 15, 4095, 4096, 4097, 9000):
            sa, sb = all_a[:length], all_b[:length]
            diff = delta_mod._bytes_sub_mod256(sa, sb)
            self.assertEqual(diff, bytes((a - b) & 0xFF for a, b in zip(sa, sb)))
            self.assertEqual(delta_mod._bytes_add_mod256(sb, diff), sa)

    def test_warm_cache_only_compiles_without_checkpoint_and_rejects_invalid_flags(self):
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory).resolve()
            fake_root = tmp / "repo"
            fake_root.mkdir()
            lock_path, lock = self._make_fake_workspace(fake_root)
            sdk_dir = self._make_fake_sdk(tmp / "media-sdk", lock, target="macos-arm64")
            dist_out = tmp / "warm-out"
            cargo_target = tmp / "cargo-target"
            calls = []

            def fake_run(args, cwd=None, env=None):
                calls.append(list(map(str, args)))
                return ""

            clean_env = {k: v for k, v in os.environ.items() if k not in package.SIGNING_ENV}
            clean_env["CARGO_TARGET_DIR"] = str(cargo_target)
            with patch.dict(os.environ, clean_env, clear=True), \
                 patch.object(package, "ROOT", fake_root), \
                 patch.object(package._media, "LOCK", lock_path), \
                 patch.object(sys, "platform", "darwin"), \
                 patch.object(package, "run", side_effect=fake_run):

                def invoke(argv):
                    with patch.object(sys, "argv", argv):
                        package.main()

                with contextlib.redirect_stderr(io.StringIO()):
                    with self.assertRaises(SystemExit) as ctx:
                        invoke([
                            "package.py", "--sdk", str(sdk_dir), "--output", str(dist_out),
                            "--version", "0.0.14", "--mode", "local", "--prepare-only", "--warm-cache-only",
                        ])
                    self.assertEqual(ctx.exception.code, 2)

                invoke([
                    "package.py", "--sdk", str(sdk_dir), "--output", str(dist_out),
                    "--version", "0.0.14", "--mode", "local",
                    "--prepare-only", "--defer-rust-source", "--defer-official-plugins", "--warm-cache-only",
                ])
                self.assertEqual(len(calls), 1)
                self.assertEqual(calls[0][:4], ["cargo", "build", "--locked", "--release"])
                self.assertFalse((dist_out / "package-checkpoint.json").exists())
                self.assertFalse((dist_out / "unsigned").exists())

    def test_sign_manifest_unlinks_private_key_if_openssl_raises_oserror(self):
        spec = spec_from_file_location("sign_manifest_cleanup_test", RELEASE_DIR / "sign-latest-manifest.py")
        sign_mod = module_from_spec(spec)
        spec.loader.exec_module(sign_mod)

        with tempfile.TemporaryDirectory() as td:
            manifest = Path(td) / "latest.json"
            manifest.write_text('{"schema":1}\n', encoding="utf-8")
            observed_key_paths: list[Path] = []

            def boom(openssl, *args):
                idx = args.index("-inkey") + 1
                p = Path(args[idx])
                observed_key_paths.append(p)
                self.assertTrue(p.is_file())
                raise OSError("openssl missing")

            with patch.object(sign_mod, "_openssl", side_effect=boom):
                with self.assertRaises(OSError):
                    sign_mod.sign_manifest(manifest, "-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----\n", [b"\x01" * 32])
            self.assertEqual(len(observed_key_paths), 1)
            self.assertFalse(observed_key_paths[0].exists())


if __name__ == "__main__":
    unittest.main()
