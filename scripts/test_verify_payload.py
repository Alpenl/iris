"""Check native distribution verification without installing or mounting anything."""

from contextlib import contextmanager
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
from unittest.mock import patch
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent / "release"))
import verify_payload as payload
import rebuild


def vendor_fixture(root: Path) -> tuple[Path, bytes]:
    vendor = root / "rust-vendor"
    crate = vendor / "libsqlite3-sys-0.40.0"
    (crate / "sqlite3").mkdir(parents=True)
    inputs = {"Cargo.toml": b'[package]\nname="libsqlite3-sys"\nversion="0.40.0"\nlicense="MIT"\n',
              "sqlite3/sqlite3.c": b"fixture", "sqlite3/sqlite3.h": b"header", "src/lib.rs": b"// fixture",
              "build.rs": b"fn main() {}", "sqlite3/bindgen_bundled_version.rs": b"// fixture",
              "LICENSE": b"fixture MIT notice"}
    for name, body in inputs.items():
        (crate / name).parent.mkdir(exist_ok=True)
        (crate / name).write_bytes(body)
    checks = {name: hashlib.sha256(body).hexdigest() for name, body in inputs.items()}
    (crate / ".cargo-checksum.json").write_text(json.dumps({"files": checks, "package": "a" * 64}))
    lock = ('version = 4\n[[package]]\nname="libsqlite3-sys"\nversion="0.40.0"\n'
            f'source="{rebuild.REGISTRY}"\nchecksum="{"a" * 64}"\n').encode()
    return vendor, lock


class RebuildTests(unittest.TestCase):
    def setUp(self):
        import package

        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.iris = self.root / "iris.tar.gz"
        self.rust = self.root / "rust.tar.gz"
        self.tree = self.root / "tree"
        self.out = self.root / "cold"
        self.vendor, self.lock = vendor_fixture(self.root)
        package.source_archive(self.vendor, self.rust, 0)
        manifest = ('[workspace]\nmembers = ["apps/desktop", "crates/iris-data", "crates/iris-plugin-host", "tools/cli"]\n'
                    '[workspace.package]\nversion = "0.0.67"\n'
                    '[patch.crates-io]\nrenderer = { path = "third_party/renderer" }\n')
        self.members = tomllib.loads(manifest)["workspace"]["members"]
        for name in payload.required_inputs(tomllib.loads(manifest)):
            path = self.tree / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"fixture")
        for member in self.members + ["third_party/renderer"]:
            self.lock += f'[[package]]\nname="{Path(member).name}"\nversion="0.0.67"\n'.encode()
            (self.tree / member / "Cargo.toml").write_text(
                f'[package]\nname="{Path(member).name}"\nversion="0.0.67"\n')
        (self.tree / "Cargo.toml").write_text(manifest)
        (self.tree / "Cargo.lock").write_bytes(self.lock)
        (self.tree / "rust-toolchain.toml").write_text('[toolchain]\nchannel="1.100.0"\n')
        self.media_lock = Path(rebuild.__file__).with_name("sources.lock.json").read_bytes()
        (self.tree / "scripts/release/sources.lock.json").write_bytes(self.media_lock)
        package.source_archive(self.tree, self.iris, 0)

    def arguments(self):
        return ["--iris-source", str(self.iris), "--iris-sha256", payload.sha256(self.iris),
                "--rust-source", str(self.rust), "--rust-sha256", payload.sha256(self.rust),
                "--output", str(self.out)]

    def test_prepare_iris_only_requires_one_clean_commit_and_no_signing_or_build(self):
        import package

        commit = "a" * 40
        expected = package.tree_hashes(self.tree)
        args = ["package.py", "--prepare-iris-only", "--version", "0.0.67",
                "--commit", commit, "--output", str(self.out)]
        with (patch.object(package, "ROOT", self.tree), patch.object(sys, "argv", args),
              patch.object(package, "source_state") as revision,
              patch.object(payload, "source_manifest", return_value=expected) as inventory,
              patch.dict(os.environ, {}, clear=True), patch.object(package.subprocess, "run") as run):
            for bad in (args[:4] + args[6:], [*args, "--mode", "release"], [*args, "--resume"],
                        [*args, "--sdk", "old"], [*args, "--reuse-rust", "old"],
                        [*args, "--prepare-rust-only"]):
                with (self.subTest(args=bad), patch.object(sys, "argv", bad),
                      patch.object(sys, "stderr", io.StringIO()), self.assertRaises(SystemExit) as result):
                    package.main()
                self.assertEqual(result.exception.code, 2)
            for state in ((commit, True), (None, None), ("b" * 40, False)):
                revision.return_value = state
                with self.subTest(state=state), self.assertRaisesRegex(RuntimeError, "clean"):
                    package.main()
                self.assertFalse(self.out.exists())
            revision.return_value = (commit, False)
            with patch.dict(os.environ, {"IRIS_WINDOWS_PFX": "fixture"}), self.assertRaisesRegex(RuntimeError, "signing"):
                package.main()
            inventory.return_value = {**expected, "apps/desktop/src/main.rs": "wrong"}
            with self.assertRaisesRegex(ValueError, "changed"):
                package.main()
            self.assertFalse(self.out.exists())
            inventory.return_value = expected
            revision.side_effect = [(commit, False), (commit, True)]
            with self.assertRaisesRegex(RuntimeError, "clean"):
                package.main()
            revision.side_effect = None
            self.assertFalse(self.out.exists())
            package.main()
            self.assertEqual(list(p.name for p in self.out.iterdir()), ["iris-corresponding-source.tar.gz"])
            lock = payload.verify_app_source(self.out / "iris-corresponding-source.tar.gz", expected)
            self.assertEqual(lock, self.lock)
            with self.assertRaisesRegex(ValueError, "fresh"):
                package.main()
            run.assert_not_called()

    def test_only_restores_checked_sources_by_default_and_never_reuses_output(self):
        args = self.arguments()
        with patch.object(rebuild.subprocess, "run") as run:
            for key in ("--iris-sha256", "--rust-sha256"):
                bad = args.copy()
                bad[bad.index(key) + 1] = "0" * 64
                with self.assertRaisesRegex(ValueError, "digest mismatch"):
                    rebuild.main(bad)
                self.assertFalse(self.out.exists())
            rebuild.main(args)
            with self.assertRaisesRegex(ValueError, "fresh output"):
                rebuild.main(args)
            run.assert_not_called()
        source = self.out / "source"
        self.assertEqual((source / ".cargo/config.toml").read_text(), rebuild.VENDOR_CONFIG)
        self.assertEqual((source / "Cargo.lock").read_bytes(), self.lock)
        self.assertEqual((source / "rust-vendor/libsqlite3-sys-0.40.0/sqlite3/sqlite3.c").read_bytes(), b"fixture")
        self.assertFalse((self.out / "target").exists())

    def test_source_changed_after_hashing_never_reaches_output_or_cargo(self):
        original = rebuild.verify_vendor_archive

        def mutate(*args, **kwargs):
            result = original(*args, **kwargs)
            with self.iris.open("ab") as file:
                file.write(b"changed after verification")
            return result

        with (patch.object(rebuild.subprocess, "run") as run,
              patch.object(rebuild, "verify_vendor_archive", side_effect=mutate),
              self.assertRaisesRegex(ValueError, "Input changed")):
            rebuild.main(self.arguments() + ["--metadata"])
        self.assertFalse(self.out.exists())
        run.assert_not_called()

    def test_cold_rebuild_requires_manifests_of_cargo_plugin_examples(self):
        import package

        manifest = self.tree / "Cargo.toml"
        member = "examples/plugins/minutes"
        manifest.write_text(manifest.read_text(encoding="utf-8").replace(
            'members = [', f'members = ["{member}", '), encoding="utf-8")
        folder = self.tree / member
        folder.mkdir(parents=True, exist_ok=True)
        (folder / "Cargo.toml").write_text('[package]\nname="minutes"\nversion="0.0.1"\n', encoding="utf-8")
        package.source_archive(self.tree, self.iris, 0)
        with self.assertRaisesRegex(ValueError, "minutes/plugin.json"):
            rebuild.main(self.arguments())
        self.assertFalse(self.out.exists())

    def test_rehashed_incomplete_app_or_contaminated_tree_cannot_enter_cargo(self):
        import package

        with patch.object(rebuild.subprocess, "run") as run:
            for name in ("scripts/release/REBUILD.md", "scripts/release/build-media.py", "scripts/check-windows-installer.py",
                         "scripts/iris_tasks.py", "scripts/release/redelivery.py", "scripts/release/publish_release.py",
                         "tests/probes/plugin_ui/panel.jsx", "tests/probes/media/timeline.mkv", "apps/desktop/app.manifest",
                         "tools/cli/src/main.rs", "crates/iris-data/src/lib.rs", "crates/iris-plugin-host/Cargo.toml",
                         "third_party/renderer/Cargo.toml", "scripts/release/build-delta.py",
                         "crates/iris-plugin-host/src/wasm.rs", "crates/iris-plugin-host/src/wasm/guest.rs",
                         "crates/iris-plugin-host/src/wasm/imports.rs", "crates/iris-plugin-host/src/wasm/memory.rs",
                         "crates/iris-plugin-host/src/wasm/tests.rs", "crates/iris-plugin-host/tests/wasm.rs",
                         "scripts/official_source.py", "Resources/OfficialSource/0.0.9/inputs.json",
                         "Resources/OfficialSource/0.0.9/scripts/build-official-plugins.py",
                         "Resources/OfficialSource/0.0.9/Cargo.lock", "Resources/OfficialSource/0.0.9/apps/desktop/Cargo.toml",
                         "Resources/OfficialSource/0.0.9/crates/iris-api/src/lib.rs", "crates/iris-plugin-webdav/src/lib.rs",
                         "Resources/Plugins/index.json", "Resources/Plugins/iris.guides.irisplugin",
                         "Resources/Plugins/iris.webdav.irisplugin", "Resources/Fonts/SpaceGrotesk-OFL.txt",
                         "Resources/Fonts/IBMPlexMono-OFL.txt", "Resources/Fonts/IBMPlexMono-Regular.ttf",
                         "scripts/release/community_plugins.py", "scripts/release/plugin_rollback.py",
                         "scripts/release/sign-latest-manifest.py", "Resources/PluginRollback.json",
                         "apps/desktop/native/thumbnails/decode.hpp", "Resources/dmg/template.dmg",
                         "Resources/NextInstall/windows.iss.in", "Resources/NextInstall/type2-runtime.LICENSE",
                         "scripts/official_packages.py", "scripts/build-example-plugins.py", "tools/cli/tests/legacy_packages.py",
                         "crates/iris-plugin-host/examples/distribution.rs",
                         "examples/plugins/amber-dial/plugin.json", "examples/plugins/skyline/plugin.json",
                         "examples/plugins/amber-dial/assets/player.json", "examples/plugins/skyline/assets/skyline.json",
                         "plugins/bundled/webdav/plugin.json", "plugins/bundled/webdav/plugin.js",
                         "tests/fixtures/learning/document-viewer/src/lib.rs", "tests/fixtures/learning/culling/plugin.json",
                         "tests/fixtures/learning/highlights/Cargo.lock", "tests/fixtures/learning/notebook/Cargo.toml"):
                path = self.tree / name
                self.assertTrue(path.is_file(), name)
                data = path.read_bytes()
                path.unlink()
                package.source_archive(self.tree, self.iris, 0)
                with self.subTest(name), self.assertRaisesRegex(ValueError, "Missing required rebuild inputs"):
                    rebuild.main(self.arguments() + ["--metadata"])
                self.assertFalse(self.out.exists())
                path.write_bytes(data)
            for name in (".cargo/config.toml", "docs/PLUGINS.md", "tests/fixtures/sdk/0.0.9/en.md",
                         "scripts/unrelated.py", "examples/plugins/reading-layout/assets/local.json",
                         "examples/plugins/cinema-ui/private.json", "examples/plugins/deep-cinema/assets/private.svg",
                         "apps/desktop/target/build.o", "tools/cli/node_modules/local.js",
                         "tests/probes/feed/private.rs", "out/local.mkv"):
                path = self.tree / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b"not a release input")
                package.source_archive(self.tree, self.iris, 0)
                with self.subTest(name), self.assertRaisesRegex(ValueError, "Unexpected build"):
                    rebuild.main(self.arguments() + ["--metadata"])
                path.unlink()
            run.assert_not_called()

    def test_archives_reject_ambiguous_paths_links_and_duplicated_json(self):
        import package

        for name in ("../outside", "a/../b", "/absolute", "folder\\file", "NUL.txt", "file:stream", "Link"):
            with tarfile.open(self.iris, "w:gz") as archive:
                entry = tarfile.TarInfo(name)
                if name == "Link":
                    entry.type, entry.linkname = tarfile.SYMTYPE, "../outside"
                archive.addfile(entry, io.BytesIO())
            with self.subTest(name), self.assertRaisesRegex(RuntimeError, "Unsafe"):
                rebuild.main(self.arguments())
            self.assertFalse(self.out.exists())
        package.source_archive(self.tree, self.iris, 0)
        path = self.vendor / "libsqlite3-sys-0.40.0/.cargo-checksum.json"
        path.write_text('{"files": {}, ' + path.read_text()[1:])
        package.source_archive(self.vendor, self.rust, 0)
        with self.assertRaisesRegex(ValueError, "duplicate JSON key"):
            rebuild.main(self.arguments())
        self.assertFalse(self.out.exists())

    def fake_cargo(self, command, *, cwd, env, check, **kwargs):
        self.assertTrue(check)
        self.assertEqual(cwd, self.out / "source")
        self.assertEqual(env["CARGO_NET_OFFLINE"], "true")
        self.assertEqual(env["RUSTUP_AUTO_INSTALL"], "0")
        self.assertEqual(env["CARGO_HOME"], str(self.out / "cargo-home"))
        self.assertEqual(env["CARGO_TARGET_DIR"], str(self.out / "target"))
        for name in ("RUSTC_WRAPPER", "CARGO_REGISTRIES_CRATES_IO_TOKEN", "IRIS_WINDOWS_PFX"):
            self.assertNotIn(name, env)
        if command in (["cargo", "--version"], ["rustc", "--version"]):
            return subprocess.CompletedProcess(command, 0, stdout=f"{command[0]} 1.100.0 (fixture)")
        self.assertIn("--locked", command)
        self.assertIn("--offline", command)
        if command[:2] == ["cargo", "metadata"]:
            self.assertIn("--all-features", command)
            self.assertNotIn("--no-deps", command)
            rows = [dict(id=m, name=Path(m).name, version="0.0.67", source=None, manifest_path=str(cwd / m / "Cargo.toml"))
                    for m in self.members + ["third_party/renderer"]]
            rows.append(dict(id="sqlite", name="libsqlite3-sys", version="0.40.0", source=rebuild.REGISTRY,
                             manifest_path=str(cwd / "rust-vendor/libsqlite3-sys-0.40.0/Cargo.toml")))
            graph = dict(workspace_root=str(cwd), resolve=dict(nodes=[dict(id=row["id"]) for row in rows]),
                         workspace_members=self.members, packages=rows)
            return subprocess.CompletedProcess(command, 0, stdout=json.dumps(graph).encode())
        self.assertEqual(command[:4], ["cargo", "build", "--locked", "--release"])
        triple = command[command.index("--target") + 1]
        windows = "windows" in triple
        linux = "linux" in triple
        self.assertEqual("iris-updater" in command, windows)
        self.assertIn("iris-pdf-worker", command)
        if windows:
            self.assertIn("+crt-static", env["RUSTFLAGS"])
            self.assertEqual(env["MPV_LIB_DIR"], str(self.root / "sdk/prefix/lib"))
        elif linux:
            self.assertNotIn("RUSTFLAGS", env)
        else:
            self.assertIn("headerpad_max_install_names", env["RUSTFLAGS"])
            self.assertNotIn("link-arg=-Wl,-S", env["RUSTFLAGS"])
            self.assertEqual(env["MPV_LIB_DIR"], str(self.root / "sdk/prefix/lib"))
        output = self.out / "target" / triple / "release"
        output.mkdir(parents=True)
        for name in (("iris.exe", "iris-updater.exe", "iris-pdf-worker.exe") if windows else ("iris", "iris-pdf-worker")):
            (output / name).write_bytes(b"test double")
        return subprocess.CompletedProcess(command, 0)

    def test_metadata_requires_pinned_tools_and_full_resolution_without_global_cache(self):
        contaminated = dict(RUSTC_WRAPPER="wrapper", CARGO_HOME="old", CARGO_TARGET_DIR="old",
                            IRIS_WINDOWS_PFX="excluded", CARGO_REGISTRIES_CRATES_IO_TOKEN="excluded")
        with (patch.dict(os.environ, contaminated),
              patch.object(rebuild.subprocess, "run", side_effect=self.fake_cargo) as run):
            rebuild.main(self.arguments() + ["--metadata"])
            self.assertEqual(run.call_count, 3)
        source = self.out / "source"
        env = run.call_args.kwargs["env"]
        for fault in ("toolchain", "checkout", "missing", "unresolved", "outside", "patch", "node", "version"):
            def mismatch(command, **kwargs):
                result = self.fake_cargo(command, **kwargs)
                if command[1] == "--version":
                    if fault == "toolchain":
                        result.stdout = "cargo 1.99.0"
                    return result
                data = json.loads(result.stdout)
                if fault == "checkout":
                    data["packages"][-1]["manifest_path"] = str(self.tree / "Cargo.toml")
                elif fault == "missing":
                    data["packages"].pop()
                elif fault == "outside":
                    data["packages"][-2]["manifest_path"] = str(self.tree / "Cargo.toml")
                elif fault == "unresolved":
                    data["resolve"] = None
                elif fault == "patch":
                    data["packages"].pop(-2)
                    data["resolve"]["nodes"].pop(-2)
                elif fault == "node":
                    data["resolve"]["nodes"].pop()
                elif fault == "version":
                    data["packages"][0]["version"] = "0.0.1"
                result.stdout = json.dumps(data).encode()
                return result
            with (self.subTest(fault), patch.object(rebuild.subprocess, "run", side_effect=mismatch),
                  self.assertRaises(ValueError)):
                rebuild.verify_metadata(source, self.lock, env)

    def test_offline_apple_build_finds_one_locked_gpui_without_another_resolution(self):
        vendor = self.root / "rust-vendor"
        installed = vendor / "gpui-0.3.0"
        installed.mkdir()
        (installed / "src").mkdir()
        (installed / "src/gpui.rs").write_bytes(b"source from verified archive")

        def entry(name, version="0.3.0"):
            return (f'[[package]]\nname="{name}"\nversion="{version}"\n'
                    f'source="{rebuild.REGISTRY}"\nchecksum="{"a" * 64}"\n').encode()

        lock = self.lock + entry("gpui_platform_apple")
        with self.assertRaises(ValueError):
            rebuild.configure_vendor(self.root, lock)
        lock += entry("gpui")
        with self.assertRaises(ValueError):
            rebuild.configure_vendor(self.root, lock + entry("gpui", "0.4.0"))
        (vendor / "gpui").mkdir()
        with self.assertRaises(ValueError):
            rebuild.configure_vendor(self.root, lock)
        (vendor / "gpui").rmdir()
        self.assertFalse((self.root / ".cargo").exists())
        rebuild.configure_vendor(self.root, lock)
        self.assertFalse(installed.exists())
        self.assertEqual((vendor / "gpui/src/gpui.rs").read_bytes(), b"source from verified archive")
        self.assertEqual((self.root / ".cargo/config.toml").read_text(), rebuild.VENDOR_CONFIG)

    def test_inherited_cargo_config_rejected_without_starting_tools(self):
        (self.root / ".cargo").mkdir()
        (self.root / ".cargo/config").write_text("[build]\nrustc-wrapper = 'unexpected'\n")
        with (patch.object(rebuild.subprocess, "run") as run,
              self.assertRaisesRegex(ValueError, "inherited Cargo configuration")):
            rebuild.main(self.arguments() + ["--metadata"])
        run.assert_not_called()

    def test_build_uses_release_flags_and_verifies_native_sdk_inventory(self):
        import package

        sdk = self.root / "sdk"
        compliance = sdk / "compliance"
        compliance.mkdir(parents=True)
        (compliance / "sources.lock.json").write_bytes(self.media_lock)
        lock = json.loads(self.media_lock)
        path = compliance / "build-manifest.json"
        lib = sdk / "prefix/lib"
        lib.mkdir(parents=True)
        header = sdk / "prefix/include/mpv/client.h"
        header.parent.mkdir(parents=True)
        header.write_bytes(b"header")
        (sdk / "prefix/bin").mkdir()
        for platform, target in (("darwin", "macos-arm64"), ("win32", "windows-x86_64")):
            self.out = self.root / target
            windows = platform == "win32"
            link = lib / ("mpv.lib" if windows else "libmpv.dylib")
            runtime = sdk / "prefix/bin/mpv.dll" if windows else link
            if windows:
                link.write_bytes(b"link fixture")
                runtime.write_bytes(b"MZ" + bytes(58) + b"\x40\0\0\0PE\0\0\x64\x86")
            else:
                runtime.write_bytes(b"\xcf\xfa\xed\xfe\x0c\0\0\x01")
            windows_only = {"shaderc", "spirv-cross", "spirv-headers", "spirv-tools", "glslang",
                            "llvm-mingw", "mingw-w64", "llvm-runtime"}
            sources = {key: value for key, value in lock["sources"].items() if windows or key not in windows_only}
            manifest = dict(schema=1, target=target, source_date_epoch=lock["source_date_epoch"],
                            sources=sources, files=package.tree_hashes(sdk / "prefix"),
                            mpv=dict(gpl=False, libmpv=True, cplayer=False, d3d11=windows),
                            ffmpeg=dict(gpl=False, version3=False, nonfree=False, chromaprint=False, shared=True))
            path.write_text(json.dumps(manifest))
            args = self.arguments() + ["--build", "--target", target, "--sdk", str(sdk),
                                       "--sdk-manifest-sha256", payload.sha256(path)]
            with (self.subTest(platform), patch.object(sys, "platform", platform),
                  patch.object(rebuild.subprocess, "run", side_effect=self.fake_cargo) as run):
                rebuild.main(args)
                self.assertEqual(run.call_count, 4)
                env = run.call_args.kwargs["env"]
                run.reset_mock()
                for fault in ("unapproved", "target", "sources", "license", "extra", "changed", "architecture"):
                    altered = dict(manifest)
                    if fault == "target":
                        altered["target"] = "macos-x86_64"
                    elif fault == "sources":
                        altered["sources"] = {k: v for k, v in sources.items() if k != "mpv"}
                    elif fault == "license":
                        altered["mpv"] = dict(manifest["mpv"], gpl=True)
                    elif fault == "extra":
                        (lib / "extra").write_bytes(b"unexpected")
                    elif fault == "changed":
                        link.write_bytes(b"changed library")
                    elif fault == "architecture":
                        runtime.write_bytes(b"wrong architecture" + bytes(48))
                        altered["files"] = package.tree_hashes(sdk / "prefix")
                    path.write_text(json.dumps(altered))
                    digest = "0" * 64 if fault == "unapproved" else payload.sha256(path)
                    with self.subTest(fault), self.assertRaises((ValueError, RuntimeError)):
                        rebuild.build_unsigned(self.out / "source", self.lock, env, target, sdk, digest)
                    (lib / "extra").unlink(missing_ok=True)
                run.assert_not_called()
            link.unlink()
            if windows:
                runtime.unlink()

    def test_next_dev_receipt_binds_cold_source_and_compilation_without_release_authority(self):
        import package

        receipt = self.root / "dev-build.json"
        args = ["--build", "--target", "linux-x86_64", "--dev-build", str(receipt), "--dev-build-sha256"]
        encoded = json.dumps(package.tree_hashes(self.tree), sort_keys=True, separators=(",", ":")).encode()
        binaries = {"iris": b"dev player", "iris-pdf-worker": b"dev worker"}
        expected = dict(schema=1, stage="offline-unsigned", channel="dev", release_eligible=False,
                        target="linux-x86_64", build=3, commit="c" * 40, version="0.0.67",
                        sdk_manifest_sha256=None, toolchain="1.100.0", rust_host="x86_64-unknown-linux-gnu",
                        source_tree_sha256=hashlib.sha256(encoded).hexdigest(),
                        unsigned={k: hashlib.sha256(v).hexdigest() for k, v in binaries.items()})

        def write(**updates):
            receipt.write_text(json.dumps(dict(expected, **updates)))
            return self.arguments() + args + [payload.sha256(receipt)]

        with patch.object(rebuild.subprocess, "run") as run:
            with self.assertRaisesRegex(ValueError, "digest mismatch"):
                rebuild.main(write()[:-1] + ["0" * 64])
            for changes in (dict(build=True), dict(version="0.0.69"), dict(channel="stable"), dict(target="macos-arm64"),
                            dict(unsigned={}), dict(release_eligible=True), dict(commit="0" * 40),
                            dict(sdk_manifest_sha256="1" * 64), dict(source_tree_sha256="1" * 64),
                            dict(toolchain="1.99.0"), dict(rust_host="aarch64-apple-darwin")):
                with self.subTest(changes=changes), self.assertRaises(ValueError):
                    rebuild.main(write(**changes))
                self.assertFalse(self.out.exists())
            run.assert_not_called()

        def cargo(command, **kwargs):
            if command == ["rustc", "-vV"]:
                return subprocess.CompletedProcess(command, 0, stdout=f"host: {expected['rust_host']}\n")
            if command[:2] != ["cargo", "build"]:
                return self.fake_cargo(command, **kwargs)
            for flag in ("--locked", "--release", "--offline"):
                self.assertIn(flag, command)
            self.assertNotIn("--target", command)
            self.assertEqual(kwargs["env"]["IRIS_NEXT_DEV_PACKAGE"], "3:" + "c" * 40)
            flags = kwargs["env"]["CARGO_ENCODED_RUSTFLAGS"].split("\x1f")
            for relative, logical in (("source", "/iris"), ("source/rust-vendor", "/cargo/deps"),
                                      ("target", "/iris/target")):
                self.assertIn(f"--remap-path-prefix={self.out / relative}={logical}", flags)
            self.assertEqual(kwargs["env"]["CARGO_PROFILE_RELEASE_LTO"], "off")
            self.assertEqual(kwargs["env"]["CARGO_PROFILE_RELEASE_DEBUG"], "0")
            folder = self.out / "target/release"
            folder.mkdir()
            for name, data in binaries.items():
                (folder / name).write_bytes(data)
            return subprocess.CompletedProcess(command, 0)

        with patch.object(sys, "platform", "linux"), patch.object(rebuild.subprocess, "run", side_effect=cargo):
            rebuild.main(write())
            self.out = self.root / "cold-2"
            binaries["iris-pdf-worker"] = b"changed worker"
            with self.assertRaisesRegex(ValueError, "unsigned binary mismatch"):
                rebuild.main(write())

    def test_linux_build_omits_macos_linker_flag_and_supports_system_or_verified_sdk(self):
        import package

        # Wrong OS must be rejected without invoking Cargo.
        for wrong_os in ("darwin", "win32"):
            self.out = self.root / f"linux-wrong-{wrong_os}"
            with (self.subTest(wrong_os=wrong_os), patch.object(sys, "platform", wrong_os),
                  patch.object(rebuild.subprocess, "run", side_effect=self.fake_cargo) as run):
                with self.assertRaisesRegex(ValueError, "target operating system"):
                    rebuild.main(self.arguments() + ["--build", "--target", "linux-x86_64"])
                self.assertEqual(run.call_count, 3)

        # Missing paired SDK args or missing required SDK on macOS/Windows must exit 2.
        for bad_extra in (
            ["--build", "--target", "linux-x86_64", "--sdk", str(self.root / "sdk")],
            ["--build", "--target", "linux-x86_64", "--sdk-manifest-sha256", "a" * 64],
            ["--build", "--target", "macos-arm64"],
            ["--build", "--target", "windows-x86_64"],
            ["--target", "linux-x86_64"],
        ):
            self.out = self.root / "bad-args"
            with (self.subTest(bad_extra=bad_extra), patch.object(sys, "stderr", io.StringIO()),
                  self.assertRaises(SystemExit) as exc):
                rebuild.main(self.arguments() + bad_extra)
            self.assertEqual(exc.exception.code, 2)

        # Linux system-libmpv offline build (no --sdk): omits macOS linker flag and MPV_LIB_DIR.
        self.out = self.root / "linux-system"
        buf = io.StringIO()
        with (patch.object(sys, "platform", "linux"),
              patch.object(rebuild.subprocess, "run", side_effect=self.fake_cargo) as run,
              patch.object(sys, "stdout", buf)):
            rebuild.main(self.arguments() + ["--build", "--target", "linux-x86_64"])
            self.assertEqual(run.call_count, 4)
            build_call = run.call_args
            build_env = build_call.kwargs["env"]
            self.assertNotIn("RUSTFLAGS", build_env)
            self.assertNotIn("MPV_LIB_DIR", build_env)
            self.assertNotIn("PKG_CONFIG_PATH", build_env)
            self.assertIn("x86_64-unknown-linux-gnu", build_call.args[0])
            self.assertNotIn("iris-updater", build_call.args[0])
        out_text = buf.getvalue()
        self.assertIn("  iris\n", out_text)
        self.assertIn("  iris-pdf-worker\n", out_text)

        # Linux verified --sdk build: sets MPV_LIB_DIR/PKG_CONFIG_PATH, keeps macOS linker flag absent.
        sdk = self.root / "linux-sdk"
        compliance = sdk / "compliance"
        compliance.mkdir(parents=True)
        (compliance / "sources.lock.json").write_bytes(self.media_lock)
        lock = json.loads(self.media_lock)
        lib = sdk / "prefix/lib"
        lib.mkdir(parents=True)
        header = sdk / "prefix/include/mpv/client.h"
        header.parent.mkdir(parents=True)
        header.write_bytes(b"header")
        so = lib / "libmpv.so.2"
        # Minimal ELF64 little-endian x86_64 (EM_X86_64 = 0x003e) header.
        elf_x64 = b"\x7fELF\x02\x01\x01" + bytes(11) + b"\x3e\x00" + bytes(44)
        so.write_bytes(elf_x64)
        manifest = dict(
            schema=1,
            target="linux-x86_64",
            source_date_epoch=lock["source_date_epoch"],
            sources={k: v for k, v in lock["sources"].items() if k in ("ffmpeg", "mpv")},
            files=package.tree_hashes(sdk / "prefix"),
            mpv=dict(gpl=False, libmpv=True, cplayer=False),
            ffmpeg=dict(gpl=False, version3=False, nonfree=False, chromaprint=False, shared=True),
        )
        manifest_path = compliance / "build-manifest.json"
        manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
        self.out = self.root / "linux-with-sdk"
        with (patch.object(sys, "platform", "linux"),
              patch.object(rebuild.subprocess, "run", side_effect=self.fake_cargo) as run):
            rebuild.main(self.arguments() + [
                "--build", "--target", "linux-x86_64",
                "--sdk", str(sdk), "--sdk-manifest-sha256", payload.sha256(manifest_path),
            ])
            self.assertEqual(run.call_count, 4)
            build_env = run.call_args.kwargs["env"]
            self.assertNotIn("RUSTFLAGS", build_env)
            self.assertEqual(build_env["MPV_LIB_DIR"], str(lib))
            self.assertEqual(build_env["PKG_CONFIG_PATH"], str(lib / "pkgconfig"))
            # Wrong ELF arch (e.g., aarch64 = 0x00b7) must fail closed.
            so.write_bytes(b"\x7fELF\x02\x01\x01" + bytes(11) + b"\xb7\x00" + bytes(44))
            manifest["files"] = package.tree_hashes(sdk / "prefix")
            manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "Wrong libmpv architecture"):
                rebuild.build_unsigned(
                    self.out / "source", self.lock, build_env, "linux-x86_64", sdk, payload.sha256(manifest_path)
                )


class VerifyPayload(unittest.TestCase):
    def test_rewritten_vendor_maps_cannot_drop_wasm_build_inputs_or_license_texts(self):
        licenses = {"LICENSE-MIT", "LICENSE-APACHE", "LICENSE-Apache-2.0_WITH_LLVM-exception"}
        isle = {"src/prelude.isle", "src/prelude_lower.isle", "src/prelude_opt.isle",
                "src/isa/aarch64/inst_neon.isle", "src/isa/aarch64/lower_dynamic_neon.isle",
                *(f"src/opts/{opt}.isle" for opt in ("arithmetic", "bitops", "cprop", "extends", "icmp", "remat",
                                                    "selects", "shifts", "skeleton", "spaceship", "spectre", "vector")),
                *(f"src/isa/{arch}/{name}.isle" for arch in ("x64", "aarch64", "pulley_shared")
                  for name in ("inst", "lower"))}
        generators = {
            "pass": "bound_var construct_and_extract conversions conversions_extern let nodebug prio_trie_bug "
                    "recursion struct test2 test3 test4 tutorial veri_spec",
            "fail": "bad_converters bound_var_type_mismatch converter_extractor_constructor error1 extra_parens "
                    "impure_expression impure_rhs multi_internal_etor multi_prio recursion_cycle recursion_direct",
            "link": "borrows convert_partial_borrows iflets multi_constructor multi_extractor test",
            "run": "iconst let_shadowing struct_test tuple_variants",
        }
        cases = [("wasmtime", "51.0.2", {"src/runtime/vm/helpers.c", "LICENSE"}),
                 ("wasmtime-internal-fiber", "51.0.2", {"src/windows.c", "LICENSE"}),
                 ("wasmtime-internal-jit-debug", "51.0.2", {"gdbjit.c"}),
                 ("cranelift-codegen", "0.138.2", isle | {"LICENSE"}),
                 ("cranelift-isle", "0.138.2", {f"isle_examples/{d}/{stem}.isle" for d, stems in generators.items()
                                                 for stem in stems.split()}),
                 *((p, "51.0.2", {"LICENSE"}) for p in (
                     "wasmtime-environ", "wasmtime-internal-cranelift", "wasmtime-internal-unwinder")),
                 *((f"cranelift-{p}", "0.138.2", {"LICENSE"}) for p in (
                     "bforest", "codegen-meta", "codegen-shared", "control", "entity", "frontend", "native")),
                 ("wat", "1.263.0", licenses), ("wast", "263.0.0", licenses),
                 *((p, "0.263.0", licenses) for p in ("wasm-encoder", "wasmparser", "wasmprinter"))]
        for name, version, needed in cases:
            prefix = f"{name}-{version}/"
            ident = f'name="{name}"\nversion="{version}"\n'
            lock = (f'[[package]]\n{ident}source="{rebuild.REGISTRY}"\nchecksum="{"a" * 64}"\n').encode()
            build = {"build.rs"} if name in (
                "wasmtime", "wasmtime-internal-cranelift", "wasmtime-internal-unwinder", "wasmtime-internal-fiber",
                "wasmtime-internal-jit-debug", "cranelift-codegen", "cranelift-isle") else set()
            manifest = ("[package]\n" + ident + ('build="build.rs"\n' if build else "")
                        + '[lib]\npath="src/lib.rs"\n').encode()
            files = needed | build | {"src/lib.rs"}
            for missing in [None, *sorted(files)]:
                bodies = {f: b"fixture" for f in files if f != missing}
                bodies["Cargo.toml"] = manifest
                digests = {f: hashlib.sha256(raw).hexdigest() for f, raw in bodies.items()}
                bodies[".cargo-checksum.json"] = json.dumps(dict(files=digests, package="a" * 64)).encode()
                def entries(*args):
                    return [(prefix + f, io.BytesIO(raw)) for f, raw in bodies.items()]

                with self.subTest(crate=name, missing=missing), patch.object(rebuild, "archive_files", side_effect=entries):
                    if missing:
                        with self.assertRaisesRegex(RuntimeError, "Missing vendored"):
                            rebuild.verify_vendor_archive(self.root / "fixture", lock)
                    else:
                        # Every file and the rewritten checksum map agree, but these are fixture bytes.
                        notices = needed & (licenses | {"LICENSE"})
                        for changed in notices:
                            approved = {n: digests[n] for n in notices - {changed}}
                            with (self.subTest(changed=changed), patch.dict(rebuild.WASM_NOTICE_DIGESTS, approved),
                                  self.assertRaisesRegex(RuntimeError, f"license digest.*{changed}")):
                                rebuild.verify_vendor_archive(self.root / "fixture", lock)
                        with patch.dict(rebuild.WASM_NOTICE_DIGESTS, {n: digests[n] for n in notices}):
                            rebuild.verify_vendor_archive(self.root / "fixture", lock)

    def test_packaged_tools_start_without_checkout_imports_or_cargo(self):
        import package

        paths = {path.relative_to(package.ROOT).as_posix(): path for path in package._application_input_paths()}
        env = {k: v for k, v in os.environ.items() if k.upper() in {"SYSTEMROOT", "WINDIR", "TEMP", "TMP", "TMPDIR"}}
        env["PATH"] = ""
        manifest = tomllib.loads(paths["Cargo.toml"].read_text(encoding="utf-8"))
        for name in payload.required_inputs(manifest):
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(paths[name].read_bytes())
        for entry in ("release/rebuild.py", "release/verify_payload.py", "release/package.py", "release/redelivery.py",
                      "release/community_plugins.py", "release/plugin_rollback.py", "release/sign-latest-manifest.py",
                      "release/verify_upgrade.py",
                      "check-windows-installer.py", "release/next_install.py", "official_packages.py"):
            with self.subTest(entry):
                subprocess.run([sys.executable, "-E", "-S", "-B", f"scripts/{entry}", "--help"],
                               cwd=self.root, check=True, env=env,
                               stdout=subprocess.DEVNULL)
        for operation in ("prepare", "verify"):
            result = subprocess.run([sys.executable, "-E", "-S", "-B", "scripts/official_packages.py",
                                     operation, "frozen"], cwd=self.root, env=env, capture_output=True)
            self.assertEqual(result.returncode, 0, (result.stderr + result.stdout).decode(errors="replace")[:1600])
            report = json.loads(result.stdout)
            self.assertEqual(set(report["static_archives"]), {"iris.guides.irisplugin", "iris.webdav.irisplugin"})
            self.assertEqual(report["installable_archives"], [])
        # Run the packaged assembly tests from the isolated subset, including templates and tree hashes.
        staged = subprocess.run([sys.executable, "-E", "-S", "-B", "scripts/test_next_install.py"],
                                cwd=self.root, env=env, capture_output=True)
        self.assertEqual(staged.returncode, 0, staged.stderr.decode(errors="replace")[-1600:])

    def test_local_patch_notice_is_bound_to_its_manifest_and_contents(self):
        import package

        directory = self.root / "third_party/renderer"
        directory.mkdir(parents=True)
        (directory / "Cargo.toml").write_text('[package]\nname="renderer"\nversion="0.3.0"\nlicense="Apache-2.0"\n')
        (directory / "LICENSE").write_bytes(b"upstream text")
        lock = b'[[package]]\nname="renderer"\nversion="0.3.0"\n'
        row = dict(name="renderer", version="0.3.0", license="Apache-2.0", license_file=None,
                   notice_basis="upstream-files", notices=["LICENSE"])
        app = package.tree_hashes(self.root)
        notices = {"renderer-0.3.0/LICENSE": app["third_party/renderer/LICENSE"]}
        with patch.object(package, "ROOT", self.root):
            rebuild.verify_notices(json.dumps([row]), lock, {}, app, notices)
            with self.assertRaisesRegex(ValueError, "Rust license declaration"):
                rebuild.verify_notices(json.dumps([dict(row, license="MIT")]), lock, {}, app, notices)
            with self.assertRaisesRegex(ValueError, "Rust license inventory"):
                rebuild.verify_notices(json.dumps([row]), lock, {}, app, {})
            (directory / "Cargo.toml").write_text('[package]\nname="renderer"\nversion="0.3.0"\nlicense="MIT"\n')
            with self.assertRaisesRegex(ValueError, "Local dependency"):
                rebuild.verify_notices(json.dumps([dict(row, license="MIT")]), lock, {}, app, notices)

    def test_every_literal_rust_include_is_available_in_the_source_inputs(self):
        import package
        import re

        sources = set(package._application_input_paths())
        root = package.ROOT
        missing = set()
        for path in sources:
            if path.suffix == ".rs":
                source = path.read_text(encoding="utf-8")
                includes = re.findall(r'include(?:_bytes|_str)?!\(\s*"([^"]+)"', source)
                includes += re.findall(r'#\[path\s*=\s*"(\.\./[^"]+)"\]', source)
                for rel in includes:
                    target = (path.parent / rel).resolve()
                    if target not in sources:
                        missing.add(target.relative_to(root).as_posix())
        self.assertEqual(missing, set())

    def test_source_bundle_preserves_host_discovery_and_example_archive_inputs(self):
        import package

        # bundled_runtime scans the manifests, and build-example-plugins
        # collects assets at run time. Neither dependency is a Rust include.
        root = package.ROOT
        tracked = subprocess.check_output(
            ["git", "ls-files", "-z", "--", ":(glob)examples/plugins/*/plugin.json",
             ":(glob)examples/plugins/*/assets/**"], cwd=root,
        ).decode("utf-8").split("\0")
        expected = set(tracked) - {""}
        self.assertTrue(expected)
        packed = {file.relative_to(root).as_posix() for file in package._application_input_paths()}
        # Compare file-walk coverage on the live checkout even before local edits are committed;
        # clean-checkout enforcement is verified separately on isolated Git repositories.
        with patch.object(payload, "source_state", return_value=("0" * 40, False)):
            verified = payload.source_manifest(root)
        required = payload.required_inputs(tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8")))
        for name, files in (("package", packed), ("verifier", verified), ("cold rebuild", required)):
            with self.subTest(inventory=name):
                self.assertEqual({p for p in files if p.startswith("examples/plugins/") and
                                  (p.endswith("/plugin.json") or "/assets/" in p)}, expected)

    def test_cli_sdk_replay_inputs_exclude_engineering_and_site_pages(self):
        import package

        paths = {p.relative_to(package.ROOT).as_posix() for p in package._application_input_paths()}
        self.assertFalse(any(name.startswith("docs/") for name in paths))
        self.assertEqual({name.removeprefix("tests/fixtures/sdk/") for name in paths
                          if name.startswith("tests/fixtures/sdk/")}, {
            "replay.rs", "reviewed.sha256", "0.0.3/plugin.json", "0.0.9/plugin.json",
            "0.0.9/commands.json", "0.0.9/optional.json", "0.0.9/settled.json",
            "0.0.9/bindings.rs", "0.0.9/bindings.d.ts",
            "0.0.10/plugin.json", "0.0.10/viewer_input.json", "0.0.10/viewer_read.json",
            "0.0.10/viewer_display.json", "0.0.10/bindings.rs", "0.0.10/bindings.d.ts",
        })

    def test_desktop_rebuild_requires_locked_patch_inputs_and_attribution(self):
        import package

        manifest = tomllib.loads((package.ROOT / "Cargo.toml").read_text(encoding="utf-8"))
        required = payload.required_inputs(manifest)
        self.assertLessEqual({f"third_party/gpui_renderer_d3d11/{relative}" for relative in (
            "Cargo.toml", "build.rs", "src/gpui_renderer_d3d11.rs", "src/directx_renderer.rs", "src/shaders.hlsl",
            "IRIS_PATCH.md", "LICENSE-APACHE", "NOTICE")}, required)
        self.assertFalse(required - {p.relative_to(package.ROOT).as_posix() for p in package._application_input_paths()})

    def test_git_source_inventory_does_not_trust_packager(self):
        import package

        root = Path(__file__).resolve().parents[1]
        # Compare file-walk coverage on the live checkout even before local edits are committed;
        # clean-checkout enforcement is verified separately on isolated Git repositories.
        with patch.object(payload, "source_state", return_value=("0" * 40, False)):
            expected = payload.source_manifest(root)
            payload.require_same("source", expected, package.application_inputs())
            encoded = json.dumps(expected, sort_keys=True, ensure_ascii=True, separators=(",", ":")).encode("ascii")
            self.assertEqual(package._next_sources(), hashlib.sha256(encoded).hexdigest())
            for missing in ("Cargo.lock", "tests/probes/media/timeline.mkv", "scripts/iris-plugin.py",
                            "apps/desktop/Cargo.toml", "third_party/gpui_renderer_d3d11/Cargo.toml"):
                index = b"".join(name.encode() + b"\0" for name in expected if name != missing)
                with self.subTest(missing=missing), patch.object(payload.subprocess, "check_output", return_value=index):
                    with self.assertRaisesRegex(ValueError, f"required source inputs.*{missing}"):
                        payload.source_manifest(root)
        for name in ("CHANGELOG.md", "examples/registry.json", "tests/fixtures/preview/right.dng",
                     "tests/probes/media/timeline.mkv", "tests/probes/media/generate.py", "scripts/iris-plugin.py"):
            changed = dict(expected)
            del changed[name]
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "missing"):
                payload.require_same("source", expected, changed)

    @contextmanager
    def synthetic_index(self, root, *, commit=True, gitignore=True):
        # Keep the synthetic index separate even when invoked from a Git hook.
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1", GIT_OPTIONAL_LOCKS="0")
        with patch.dict(os.environ, env, clear=True):
            if gitignore and not (root / ".gitignore").exists():
                (root / ".gitignore").write_text("node_modules/\ntarget/\n__pycache__/\nout/\n", encoding="utf-8")
            subprocess.run(["git", "init", "-q"], cwd=root, check=True)
            subprocess.run(["git", "add", "-A"], cwd=root, check=True)
            if commit:
                subprocess.run(
                    ["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                     "commit", "-qm", "fixture"],
                    cwd=root,
                    check=True,
                )
            yield

    def test_build_inputs_outside_cargo_members_survive_and_omissions_fail(self):
        import package

        root = self.root.resolve()
        inputs = {
            "Cargo.toml", "Cargo.lock", "deny.toml", "rust-toolchain.toml", "CHANGELOG.md",
            "LICENSE-MIT", "examples/registry.json", "scripts/build-official-plugins.py",
            "scripts/official_source.py", "scripts/official_packages.py", "scripts/build-example-plugins.py",
            "tools/cli/tests/legacy_packages.py",
            "scripts/check-windows-installer.py", "scripts/test_next_install.py", "scripts/release/next_install.py",
            "scripts/release/redelivery.py", "scripts/release/publish_release.py",
            "scripts/release/next_install_layout.py", "Resources/AppIcon.icns", "Resources/AppIcon.svg",
            "scripts/release/community_plugins.py", "scripts/release/plugin_rollback.py",
            "scripts/release/sign-latest-manifest.py", "scripts/release/verify_upgrade.py", "Resources/PluginRollback.json",
            "Resources/NextInstall/AppRun.in", "Resources/NextInstall/desktop.in", "Resources/NextInstall/windows.iss.in",
            "Resources/NextInstall/type2-runtime.LICENSE",
            *(f"tests/fixtures/learning/{guest}/{name}"
              for guest in ("document-viewer", "highlights", "culling", "notebook")
              for name in ("Cargo.toml", "Cargo.lock", "plugin.json", "src/lib.rs")),
            *(f"tests/fixtures/learning/{guest}/src/tests.rs" for guest in ("document-viewer", "highlights", "culling")),
            *("scripts/release/" + f for f in (
                "REBUILD.md", "rebuild.py", "verify_payload.py", "package.py", "package_manifest.py",
                "macos_identity.py", "thumbnails.py", "plugin_runtime.py", "windows-installer.iss",
                "build-delta.py", "check-release-gate.py", "install-inno.ps1",
                "build-media.py", "verify-media.py", "fetch-media-sdk.py", "sources.lock.json",
                "media-sdk-prebuilt.lock.json", "fixtures/audio-switch.m4a", "fixtures/audio-switch.mka",
                "fixtures/avs3-8k.ts",
            )),
            "examples/plugins/reading-layout/plugin.json", "examples/plugins/reading-layout/assets/main.json",
            "examples/plugins/slate-minimal/plugin.json", "examples/plugins/playback-desk/plugin.json",
            "examples/plugins/amber-dial/plugin.json", "examples/plugins/skyline/plugin.json",
            "examples/plugins/skyline/assets/skyline.json",
            *(f"examples/plugins/amber-dial/assets/{part}" for part in (
                "disc-grooves.svg", "lyrics.json", "play.svg", "player.json",
                "locales/en.json", "locales/ja.json", "locales/zh-Hans.json",
            )),
            "examples/plugins/cinema-ui/plugin.json", "examples/plugins/daylight-studio/plugin.json",
            "examples/plugins/nordic-glass/plugin.json", "examples/plugins/pot-studio/plugin.json",
            "examples/plugins/deep-cinema/plugin.json", "examples/plugins/deep-cinema/assets/cinema.json",
            "examples/plugins/playback-desk/assets/desk.json", "examples/plugins/playback-desk/assets/notes.json",
            *(f"examples/plugins/{project}/assets/{file}"
              for project in ("deep-cinema", "playback-desk")
              for file in ("play.svg", "locales/en.json", "locales/zh-Hans.json")),
            "tests/probes/plugin_ui/plugin.json", "tests/probes/plugin_ui/panel.jsx", "tests/probes/plugin_ui/command.js",
            "tests/probes/photo_tiles/panorama.rs",
            "tests/probes/sync_group/camera-a.mkv", "tests/probes/sync_group/camera-b.mkv",
            "tests/probes/sync_group/arm.c3d", "tests/probes/sync_group/generate.py",
            "tests/probes/feed/player.rs", "tests/probes/webdav_viewer/source.rs", "tests/probes/pdf_component/fixture.rs", "tests/fixtures/sdk/replay.rs", "tests/fixtures/sdk/reviewed.sha256",
            "tests/fixtures/sdk/0.0.3/plugin.json",
            "crates/iris-plugin-sdk/examples/viewer/Cargo.toml", "crates/iris-plugin-sdk/examples/viewer/Cargo.lock",
            "crates/iris-plugin-sdk/examples/viewer/src/lib.rs", "crates/iris-plugin-sdk/examples/viewer/plugin.json",
            *("tests/fixtures/sdk/0.0.10/" + f for f in (
                "plugin.json", "viewer_input.json", "viewer_read.json", "viewer_display.json", "bindings.rs", "bindings.d.ts")),
            *("tests/fixtures/sdk/0.0.9/" + f for f in (
                "plugin.json", "commands.json", "settled.json", "optional.json", "bindings.rs", "bindings.d.ts")),
            *("tests/fixtures/preview/" + f for f in ("README.md", "generate.py", "plain.jxl", "alpha.jxl", "right.dng")),
        }
        extra = {
            "contracts/public.json", "sdk/typescript/package-lock.json", "build/linux/recipe.toml",
            "plugins/bundled/demo/plugin.json", "Resources/icon.svg", "apps/desktop/build.rs", "tools/codegen/schema.json",
            "scripts/iris-plugin.py", "tests/probes/media/generate.py", "tests/probes/media/timeline.mkv",
            "crates/iris-media/tests/clockwise.jpg",
            "scripts/legacy_snapshot.py", "scripts/run_evidence.py", "scripts/iris_tasks.py", "scripts/docs_baseline.py",
            "scripts/fixtures/iris-next-baseline.json", "scripts/fixtures/iris-legacy-release.json",
        }
        unrelated = {"out/local.mkv", "tests/probes/media/debug.mkv", "tests/probes/media/out/local.mkv",
                     "docs/PLUGINS.md", "tests/fixtures/sdk/0.0.9/en.md", "tests/probes/feed/private.rs",
                     "tests/probes/plugin_ui/private.js", "examples/plugins/reading-layout/assets/local.json",
                     "examples/plugins/cinema-ui/local.json", "scripts/fixtures/unrelated.json"}
        for name in inputs | extra | unrelated:
            f = root / name
            f.parent.mkdir(parents=True, exist_ok=True)
            f.write_text("[workspace]\nmembers = []\n" if name == "Cargo.toml" else name, encoding="utf-8")
        with self.synthetic_index(root), patch.object(package, "ROOT", root):
            for cache in ("sdk/typescript/node_modules", "tools/codegen/target", "build/__pycache__"):
                (root / cache).mkdir(parents=True)
                (root / cache / "scratch").touch()
            expected = payload.source_manifest(root)
            self.assertEqual(set(expected), inputs | extra)
            payload.require_same("source", expected, package.application_inputs())
            destination = root / "out"
            package.application_source(destination)
            archive = destination / "source.tar.gz"
            staged = destination / "iris-source"
            package.source_archive(staged, archive, 0)
            payload.verify_app_source(archive, expected)
            (staged / "tests/probes/media/timeline.mkv").unlink()
            package.source_archive(staged, archive, 0)
            with self.assertRaisesRegex(ValueError, "missing=.*tests/probes/media/timeline.mkv"):
                payload.verify_app_source(archive, expected)
            for name in extra:
                with self.subTest(name=name):
                    f = root / name
                    data = f.read_bytes()
                    f.unlink()
                    with self.assertRaisesRegex(ValueError, "missing"):
                        payload.require_same("source", expected, package.application_inputs())
                    f.write_bytes(data)

    def test_source_directory_spelling_must_be_portable(self):
        import package

        for spelling in ("resources", "Apps", "Build", "Contracts", "SDK", "Tools", "Plugins/bundled", "plugins/Bundled"):
            directory = "Resources" if spelling == "resources" else spelling.lower()
            with self.subTest(spelling=spelling), tempfile.TemporaryDirectory(dir=self.root) as work:
                root = Path(work).resolve()
                wrong = root / spelling
                wrong.mkdir(parents=True)
                (wrong / "input").touch()
                (root / "Cargo.toml").write_text("[workspace]\nmembers = []\n")
                with patch.object(package, "ROOT", root), self.assertRaisesRegex(RuntimeError, directory):
                    package.application_inputs()
                with self.synthetic_index(root), self.assertRaisesRegex(ValueError, f"Wrong case in Git, expected {directory}/"):
                    payload.source_manifest(root)

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.zip = self.root / "Iris.zip"

    def test_inno_must_match_portable_except_for_its_generated_uninstaller(self):
        folder = self.root / "Iris"
        folder.mkdir()
        worker_bytes = b"pdf-worker"
        worker_sha = hashlib.sha256(worker_bytes).hexdigest().encode() + b"\n"
        with zipfile.ZipFile(self.zip, "w") as z:
            z.writestr("Iris/iris.exe", b"app")
            z.writestr("Iris/iris-updater.exe", b"helper")
            z.writestr("Iris/iris-pdf-worker.exe", worker_bytes)
            z.writestr("Iris/iris-pdf-worker.sha256", worker_sha)
            z.writestr("Iris/mpv.dll", b"media")
            for name in ("iris-thumbnails.exe", "IrisThumbnail.dll"):
                z.writestr("Iris/" + name, b"shell")
                (folder / name).write_bytes(b"shell")
        for f, body in (("iris.exe", b"app"), ("iris-updater.exe", b"helper"),
                        ("iris-pdf-worker.exe", worker_bytes), ("iris-pdf-worker.sha256", worker_sha),
                        ("mpv.dll", b"media"),
                        ("unins000.exe", b"u"), ("unins000.dat", b"u")):
            (folder / f).write_bytes(body)
        payload.verify_installed(self.zip, folder, windows=True)
        (folder / "unins000-other.exe").write_bytes(b"unexpected")
        with self.assertRaisesRegex(ValueError, "extra=.*unins000-other.exe"):
            payload.verify_installed(self.zip, folder, windows=True)
        (folder / "unins000-other.exe").unlink()
        (folder / "mpv.dll").write_bytes(b"other")
        with self.assertRaisesRegex(ValueError, "changed=.*mpv.dll"):
            payload.verify_installed(self.zip, folder, windows=True)
        (folder / "mpv.dll").unlink()
        with self.assertRaisesRegex(ValueError, "missing=.*mpv.dll"):
            payload.verify_installed(self.zip, folder, windows=True)

    def test_windows_archive_requires_native_updater_helper(self):
        folder = self.root / "Iris"
        folder.mkdir()
        worker_bytes = b"pdf-worker"
        worker_sha = hashlib.sha256(worker_bytes).hexdigest().encode() + b"\n"
        with zipfile.ZipFile(self.zip, "w") as z:
            z.writestr("Iris/iris.exe", b"app")
        (folder / "iris.exe").write_bytes(b"app")
        with self.assertRaisesRegex(ValueError, "iris-updater\\.exe"):
            payload.verify_installed(self.zip, folder, windows=True)

        with zipfile.ZipFile(self.zip, "a") as z:
            z.writestr("Iris/iris-updater.exe", b"helper")
        with self.assertRaisesRegex(ValueError, "iris-pdf-worker\\.exe"):
            payload.verify_installed(self.zip, folder, windows=True)

        with zipfile.ZipFile(self.zip, "a") as z:
            z.writestr("Iris/iris-pdf-worker.exe", worker_bytes)
        with self.assertRaisesRegex(ValueError, "iris-pdf-worker\\.sha256"):
            payload.verify_installed(self.zip, folder, windows=True)

        with zipfile.ZipFile(self.zip, "a") as z:
            z.writestr("Iris/iris-pdf-worker.sha256", worker_sha)
        with self.assertRaisesRegex(ValueError, "Explorer thumbnail"):
            payload.verify_installed(self.zip, folder, windows=True)

    def test_no_alias_or_traversal_or_links(self):
        for name in ("Iris/../a", "Iris//a", "Iris/./a", "Iris\\a", "Iris/A", "Iris/file:stream", "Other/a"):
            with self.subTest(name), zipfile.ZipFile(self.zip, "w") as z:
                z.writestr("Iris/a", b"a")
                z.writestr(name, b"x")
            with zipfile.ZipFile(self.zip) as z, self.assertRaises(ValueError):
                payload.zip_files(z, "Iris")
        with zipfile.ZipFile(self.zip, "w") as z:
            link = zipfile.ZipInfo("Iris/app")
            link.external_attr = (stat.S_IFLNK | 0o777) << 16
            z.writestr(link, b"/outside")
        with zipfile.ZipFile(self.zip) as z, self.assertRaisesRegex(ValueError, "link"):
            payload.zip_files(z, "Iris")

    @unittest.skipIf(sys.platform == "win32", "Unix executable bits")
    def test_mac_executable_mode_matches(self):
        folder = self.root / "Iris.app"
        binary = folder / "Contents/MacOS/iris"
        worker = folder / "Contents/MacOS/iris-pdf-worker"
        digest_file = folder / "Contents/Resources/iris-pdf-worker.sha256"
        binary.parent.mkdir(parents=True)
        digest_file.parent.mkdir(parents=True)
        binary.write_bytes(b"app")
        binary.chmod(0o755)
        worker.write_bytes(b"pdf-worker")
        worker.chmod(0o755)
        digest_file.write_text(hashlib.sha256(b"pdf-worker").hexdigest() + "\n", encoding="utf-8")
        with zipfile.ZipFile(self.zip, "w") as z:
            z.write(binary, "Iris.app/Contents/MacOS/iris")
            z.write(worker, "Iris.app/Contents/MacOS/iris-pdf-worker")
            z.write(digest_file, "Iris.app/Contents/Resources/iris-pdf-worker.sha256")
            z.writestr("__MACOSX/._metadata", b"fork")
        with self.assertRaisesRegex(ValueError, "Quick Look extension"):
            payload.verify_installed(self.zip, folder, windows=False)
        ext = folder / "Contents/Helpers/IrisThumbnails.appex/Contents"
        (ext / "MacOS").mkdir(parents=True)
        with zipfile.ZipFile(self.zip, "a") as z:
            for name in ("Info.plist", "MacOS/IrisThumbnails"):
                file = ext / name
                file.write_bytes(b"ql")
                if name.startswith("MacOS"):
                    file.chmod(0o755)
                z.write(file, file.relative_to(self.root).as_posix())
        payload.verify_installed(self.zip, folder, windows=False)
        binary.chmod(0o644)
        with self.assertRaisesRegex(ValueError, "changed=.*MacOS/iris"):
            payload.verify_installed(self.zip, folder, windows=False)

    def test_disk_image_detaches_even_on_failed_validation(self):
        with (patch.object(payload.subprocess, "run") as run,
              patch.object(Path, "is_mount", return_value=True),
              patch.object(payload, "verify_installed", side_effect=ValueError("bad payload"))):
            with self.assertRaisesRegex(ValueError, "bad payload"):
                payload.verify_dmg(self.root / "image.dmg", self.zip)
        commands = [call.args[0] for call in run.call_args_list]
        self.assertEqual([cmd[1] for cmd in commands], ["verify", "attach", "detach"])
        self.assertIn("-readonly", commands[1])
        self.assertEqual(commands[1][-2], commands[-1][-1])

    def test_sidecars_are_bound_to_both_package_and_checkout(self):
        import package

        stem = "Iris-0.0.35-macos-arm64"
        prefix = "Iris.app/Contents/Resources/compliance/"
        media = self.root / f"{stem}.corresponding-source.tar.gz"
        rust = self.root / f"{stem}.rust-corresponding-source.tar.gz"
        app = self.root / f"{stem}.iris-corresponding-source.tar.gz"
        media.write_bytes(b"media")
        vendor, lock = vendor_fixture(self.root)
        package.source_archive(vendor, rust, 0)
        source = self.root / "source"
        source.mkdir()
        (source / "Cargo.toml").write_bytes(b"iris")
        (source / "Cargo.lock").write_bytes(lock)
        (source / "Resources/Fonts").mkdir(parents=True)
        license_files = {"LICENSE-MIT": b"MIT terms",
                         "font-licenses/IBMPlexMono-OFL.txt": b"IBM Plex OFL",
                         "font-licenses/SpaceGrotesk-OFL.txt": b"Space Grotesk OFL"}
        for name, body in license_files.items():
            (source / name.replace("font-licenses/", "Resources/Fonts/")).write_bytes(body)
        package.source_archive(source, app, 0)
        expected = package.tree_hashes(source)
        record = dict(name="libsqlite3-sys", version="0.40.0", license="MIT", license_file=None,
                      notice_basis="upstream-files", notices=["LICENSE"])

        def write_zip(*, config=rebuild.VENDOR_CONFIG, rows=(record,), body=b"fixture MIT notice",
                      texts=license_files):
            refs = "".join(f"{payload.sha256(p)}  {p.name}\n" for p in (media, rust, app))
            with zipfile.ZipFile(self.root / (stem + ".zip"), "w") as z:
                z.writestr(prefix + "sources.lock.json", b"lock")
                z.writestr(prefix + "CORRESPONDING-SOURCE.txt", refs)
                z.writestr(prefix + "cargo-vendor-config.toml", config)
                z.writestr(prefix + "rust-license-manifest.json", json.dumps(rows))
                z.writestr(prefix + "rust-licenses/libsqlite3-sys-0.40.0/LICENSE", body)
                for name, text in texts.items():
                    z.writestr(prefix + name, text)

        write_zip()
        payload.verify_sources(self.root, stem, expected, b"lock")
        with self.assertRaisesRegex(ValueError, "media lock"):
            payload.verify_sources(self.root, stem, expected, b"new")
        with self.assertRaisesRegex(ValueError, "changed=.*Cargo.toml"):
            payload.verify_sources(self.root, stem, {**expected, "Cargo.toml": "wrong"}, b"lock")
        for name in license_files:
            for replacement in (None, b"changed terms"):
                changed = dict(license_files)
                if replacement is None:
                    del changed[name]
                else:
                    changed[name] = replacement
                write_zip(texts=changed)
                with self.subTest(name=name, replacement=replacement), self.assertRaisesRegex(ValueError, "license"):
                    payload.verify_sources(self.root, stem, expected, b"lock")
        write_zip(texts={**license_files, "font-licenses/untracked.txt": b"untracked"})
        with self.assertRaisesRegex(ValueError, "license"):
            payload.verify_sources(self.root, stem, expected, b"lock")
        for changes in (dict(config=rebuild.VENDOR_CONFIG.replace("rust-vendor", "../old")),
                        dict(rows=[dict(record, name="libsqlite3", version="sys-0.40.0")]),
                        dict(rows=[dict(record, unexpected=True)]),
                        dict(rows=[]), dict(rows=[record, record]), dict(rows=[dict(record, license="ISC")]),
                        dict(rows=[dict(record, notices=[])]), dict(body=b"other")):
            with self.subTest(changes=changes), self.assertRaisesRegex(ValueError, "Cargo source|Rust license"):
                write_zip(**changes)
                payload.verify_sources(self.root, stem, expected, b"lock")
        # Rehashing all three references cannot hide a missing native SQLite input.
        (vendor / "libsqlite3-sys-0.40.0/sqlite3/sqlite3.c").unlink()
        package.source_archive(vendor, rust, 0)
        write_zip()
        with self.assertRaisesRegex(RuntimeError, "checksum mismatch"):
            payload.verify_sources(self.root, stem, expected, b"lock")
        # Even a rewritten checksum map cannot omit an input known to the bundled SQLite build.
        path = vendor / "libsqlite3-sys-0.40.0/.cargo-checksum.json"
        checks = json.loads(path.read_bytes())
        del checks["files"]["sqlite3/sqlite3.c"]
        path.write_text(json.dumps(checks))
        package.source_archive(vendor, rust, 0)
        write_zip()
        with self.assertRaisesRegex(RuntimeError, "SQLite"):
            payload.verify_sources(self.root, stem, expected, b"lock")
        rust.write_bytes(b"else")
        with self.assertRaisesRegex(ValueError, "changed=.*rust-corresponding"):
            payload.verify_sources(self.root, stem, expected, b"lock")

    def test_source_manifest_rejects_dirty_uncommitted_wrong_head_and_non_git_checkouts(self):
        import package

        root = (self.root / "repo").resolve()
        root.mkdir()
        manifest = ('[workspace]\nmembers = ["apps/desktop"]\n'
                    '[workspace.package]\nversion = "0.0.67"\n')
        for name in payload.required_inputs(tomllib.loads(manifest)):
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"fixture")
        (root / "Cargo.toml").write_text(manifest, encoding="utf-8")
        (root / "apps/desktop/Cargo.toml").write_text('[package]\nname="iris"\nversion="0.0.67"\n', encoding="utf-8")
        (root / "scripts/release/sources.lock.json").write_bytes(
            Path(rebuild.__file__).with_name("sources.lock.json").read_bytes()
        )

        # Counterexample 1: non-Git directory fails closed.
        with self.assertRaisesRegex(ValueError, "clean Git commit"):
            payload.source_manifest(root)

        # Counterexample 2: git init + git add without a commit (unborn HEAD) fails closed.
        with self.synthetic_index(root, commit=False):
            with self.assertRaisesRegex(ValueError, "clean Git commit"):
                payload.source_manifest(root)
            subprocess.run(
                ["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                 "commit", "-qm", "initial"],
                cwd=root,
                check=True,
            )
            head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()

            # Normal control: clean checkout at HEAD passes (with and without explicit commit pin).
            clean = payload.source_manifest(root)
            self.assertEqual(payload.source_manifest(root, commit=head), clean)
            with patch.object(package, "ROOT", root):
                self.assertEqual(package._require_clean_checkout(), head)
                self.assertEqual(package._require_clean_checkout(head, required=True), head)

            # Counterexample 3: wrong commit pin fails closed.
            other = "0" * 39 + ("1" if not head.endswith("1") else "2")
            with self.assertRaisesRegex(ValueError, f"expected {other}"):
                payload.source_manifest(root, commit=other)
            with patch.object(package, "ROOT", root), self.assertRaisesRegex(RuntimeError, "requested commit"):
                package._require_clean_checkout(other, required=True)

            # Counterexample 4: modified tracked file (mixed-commit worktree contamination) fails closed.
            tracked_file = root / "apps/desktop/src/main.rs"
            original = tracked_file.read_bytes()
            tracked_file.write_bytes(original + b"\n// foreign commit edit\n")
            with self.assertRaisesRegex(ValueError, "clean Git commit"):
                payload.source_manifest(root)
            with patch.object(package, "ROOT", root), self.assertRaisesRegex(RuntimeError, "clean"):
                package._require_clean_checkout()
            # Staged uncommitted change also fails closed.
            subprocess.run(["git", "add", "apps/desktop/src/main.rs"], cwd=root, check=True)
            with self.assertRaisesRegex(ValueError, "clean Git commit"):
                payload.source_manifest(root)
            tracked_file.write_bytes(original)
            subprocess.run(["git", "add", "apps/desktop/src/main.rs"], cwd=root, check=True)
            self.assertEqual(payload.source_manifest(root), clean)

            # Counterexample 5: untracked non-ignored file fails closed.
            stray = root / "apps/desktop/src/stray.rs"
            stray.write_text("pub fn stray() {}\n", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "clean Git commit"):
                payload.source_manifest(root)
            stray.unlink()
            self.assertEqual(payload.source_manifest(root), clean)

            # Counterexample 6: TOCTOU dirtying during hashing fails closed.
            real_sha = payload.sha256
            dirtied = False

            def dirty_mid_scan(path):
                nonlocal dirtied
                if not dirtied and path.name == "Cargo.toml":
                    dirtied = True
                    tracked_file.write_bytes(original + b"\n// mid-scan contamination\n")
                return real_sha(path)

            with patch.object(payload, "sha256", side_effect=dirty_mid_scan):
                with self.assertRaisesRegex(ValueError, "clean Git commit"):
                    payload.source_manifest(root)
            tracked_file.write_bytes(original)

            # Counterexample 7: nested non-Git extracted directory inside a Git repo cannot borrow parent HEAD.
            nested = root / "out/extracted"
            nested.mkdir(parents=True)
            (nested / "Cargo.toml").write_text(manifest, encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "clean Git commit"):
                payload.source_manifest(nested)

    def test_verify_payload_cli_distinguishes_repo_git_mode_from_standalone_offline_archive(self):
        import package

        tree = (self.root / "source-tree").resolve()
        tree.mkdir()
        vendor, lock = vendor_fixture(self.root)
        manifest = ('[workspace]\nmembers = ["apps/desktop"]\n'
                    '[workspace.package]\nversion = "0.0.67"\n')
        for name in payload.required_inputs(tomllib.loads(manifest)):
            path = tree / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"fixture")
        (tree / "Cargo.toml").write_text(manifest, encoding="utf-8")
        (tree / "apps/desktop/Cargo.toml").write_text('[package]\nname="iris"\nversion="0.0.67"\n', encoding="utf-8")
        (tree / "Cargo.lock").write_bytes(lock)
        (tree / "LICENSE-MIT").write_bytes(b"MIT terms")
        media_lock = Path(rebuild.__file__).with_name("sources.lock.json").read_bytes()
        (tree / "scripts/release/sources.lock.json").write_bytes(media_lock)
        (tree / "Resources/Fonts/IBMPlexMono-OFL.txt").write_bytes(b"IBM Plex OFL")
        (tree / "Resources/Fonts/SpaceGrotesk-OFL.txt").write_bytes(b"Space Grotesk OFL")

        dist = self.root / "dist"
        dist.mkdir()
        stem = "Iris-0.0.67-windows-x86_64"
        media = dist / f"{stem}.corresponding-source.tar.gz"
        rust = dist / f"{stem}.rust-corresponding-source.tar.gz"
        app = dist / f"{stem}.iris-corresponding-source.tar.gz"
        media.write_bytes(b"media")
        package.source_archive(vendor, rust, 0)
        package.source_archive(tree, app, 0)
        trusted_copy = self.root / "trusted-iris-source.tar.gz"
        trusted_copy.write_bytes(app.read_bytes())
        trusted_sha = payload.sha256(trusted_copy)

        record = dict(name="libsqlite3-sys", version="0.40.0", license="MIT", license_file=None,
                      notice_basis="upstream-files", notices=["LICENSE"])
        prefix = "Iris/compliance/"
        refs = "".join(f"{payload.sha256(p)}  {p.name}\n" for p in (media, rust, app))
        with zipfile.ZipFile(dist / (stem + ".zip"), "w") as z:
            z.writestr(prefix + "sources.lock.json", media_lock)
            z.writestr(prefix + "CORRESPONDING-SOURCE.txt", refs)
            z.writestr(prefix + "cargo-vendor-config.toml", rebuild.VENDOR_CONFIG)
            z.writestr(prefix + "rust-license-manifest.json", json.dumps([record]))
            z.writestr(prefix + "rust-licenses/libsqlite3-sys-0.40.0/LICENSE", b"fixture MIT notice")
            z.writestr(prefix + "LICENSE-MIT", b"MIT terms")
            z.writestr(prefix + "font-licenses/IBMPlexMono-OFL.txt", b"IBM Plex OFL")
            z.writestr(prefix + "font-licenses/SpaceGrotesk-OFL.txt", b"Space Grotesk OFL")

        # Standalone offline verification outside any Git checkout works with explicit SHA-256 pin.
        payload.main([
            "--dist", str(dist), "--version", "0.0.67", "--target", "windows-x86_64",
            "--iris-source", str(trusted_copy), "--iris-sha256", trusted_sha,
        ])
        # Counterexample: mismatched pin or missing companion flag fails closed.
        with self.assertRaisesRegex(ValueError, "digest mismatch"):
            payload.main([
                "--dist", str(dist), "--version", "0.0.67", "--target", "windows-x86_64",
                "--iris-source", str(trusted_copy), "--iris-sha256", "0" * 64,
            ])
        for bad_cli in (
            ["--dist", str(dist), "--version", "0.0.67", "--target", "windows-x86_64",
             "--iris-source", str(trusted_copy)],
            ["--dist", str(dist), "--version", "0.0.67", "--target", "windows-x86_64",
             "--iris-source", str(trusted_copy), "--iris-sha256", trusted_sha, "--commit", "a" * 40],
        ):
            with self.subTest(bad_cli=bad_cli), patch.object(sys, "stderr", io.StringIO()):
                with self.assertRaises(SystemExit) as ctx:
                    payload.main(bad_cli)
                self.assertEqual(ctx.exception.code, 2)

    def test_traditional_package_rejects_dirty_git_checkout_and_wrong_commit_pin(self):
        import package

        repo = (self.root / "pkg-repo").resolve()
        repo.mkdir()
        manifest = ('[workspace]\nmembers = ["apps/desktop"]\n'
                    '[workspace.package]\nversion = "0.0.67"\n')
        for name in payload.required_inputs(tomllib.loads(manifest)):
            path = repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"fixture")
        (repo / "Cargo.toml").write_text(manifest, encoding="utf-8")
        (repo / "apps/desktop/Cargo.toml").write_text('[package]\nname="iris"\nversion="0.0.67"\n', encoding="utf-8")
        (repo / "Cargo.lock").write_text(
            'version = 4\n\n[[package]]\nname = "demo"\nversion = "0.1.0"\n'
            f'source = "{rebuild.REGISTRY}"\nchecksum = "{"a" * 64}"\n',
            encoding="utf-8",
        )
        lock_path = repo / "scripts/release/sources.lock.json"
        lock_path.write_bytes(Path(rebuild.__file__).with_name("sources.lock.json").read_bytes())

        with self.synthetic_index(repo):
            head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
            tracked = repo / "apps/desktop/src/main.rs"
            original = tracked.read_bytes()
            tracked.write_bytes(original + b"\n// dirty traditional build\n")
            out_dirty = self.root / "rust-out-dirty"
            with (patch.object(package, "ROOT", repo),
                  patch.object(package._media, "LOCK", lock_path),
                  patch.object(sys, "argv", [
                      "package.py", "--output", str(out_dirty), "--version", "0.0.67",
                      "--mode", "release", "--prepare-rust-only",
                  ]),
                  patch.object(package, "run") as run_mock):
                with self.assertRaisesRegex(RuntimeError, "clean"):
                    package.main()
                run_mock.assert_not_called()
                self.assertFalse(out_dirty.exists())

            # Clean tree with wrong --commit pin fails closed before running cargo-deny.
            tracked.write_bytes(original)
            wrong = "a" * 39 + ("b" if not head.endswith("b") else "c")
            out_wrong = self.root / "rust-out-wrong"
            with (patch.object(package, "ROOT", repo),
                  patch.object(package._media, "LOCK", lock_path),
                  patch.object(sys, "argv", [
                      "package.py", "--output", str(out_wrong), "--version", "0.0.67",
                      "--mode", "release", "--prepare-rust-only", "--commit", wrong,
                  ]),
                  patch.object(package, "run") as run_mock):
                with self.assertRaisesRegex(RuntimeError, "requested commit"):
                    package.main()
                run_mock.assert_not_called()
                self.assertFalse(out_wrong.exists())

            # Normal control: clean Git checkout succeeds, records commit in checkpoint identity,
            # and catches mid-run dirtying before marking prepared.
            vendor_src, vendor_lock = vendor_fixture(self.root / "pkg-vendor-fixture")
            (repo / "Cargo.lock").write_bytes(vendor_lock)
            subprocess.run(["git", "add", "Cargo.lock"], cwd=repo, check=True)
            subprocess.run(
                ["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                 "commit", "-qm", "lock"],
                cwd=repo,
                check=True,
            )
            head2 = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()

            def fake_rust_notices(notices, env, checkpoint, state):
                shutil.copytree(vendor_src, notices / "rust-vendor")
                (notices / "cargo-vendor-config.toml").write_text(rebuild.VENDOR_CONFIG, encoding="utf-8")
                (notices / "rust-license-manifest.json").write_text(
                    json.dumps([dict(name="libsqlite3-sys", version="0.40.0", license="MIT",
                                     license_file=None, notice_basis="upstream-files", notices=["LICENSE"])]),
                    encoding="utf-8",
                )
                lic = notices / "rust-licenses/libsqlite3-sys-0.40.0/LICENSE"
                lic.parent.mkdir(parents=True, exist_ok=True)
                lic.write_bytes(b"fixture MIT notice")
                (notices / "LICENSE-MIT").write_bytes((repo / "LICENSE-MIT").read_bytes())
                state["rust_notices"] = True
                package.save_checkpoint(checkpoint, state)

            out_clean = self.root / "rust-out-clean"
            with (patch.object(package, "ROOT", repo),
                  patch.object(package._media, "LOCK", lock_path),
                  patch.object(package, "run", return_value=""),
                  patch.object(package, "rust_notices", side_effect=fake_rust_notices),
                  patch.object(sys, "argv", [
                      "package.py", "--output", str(out_clean), "--version", "0.0.67",
                      "--mode", "release", "--prepare-rust-only", "--commit", head2,
                  ])):
                package.main()
            cp = json.loads((out_clean / "package-checkpoint.json").read_text(encoding="utf-8"))
            self.assertEqual(cp["identity"]["commit"], head2)
            self.assertTrue(cp.get("prepared"))

            # Mid-run dirtying during prepare_rust_only fails closed before setting prepared.
            def dirty_during_notices(notices, env, checkpoint, state):
                fake_rust_notices(notices, env, checkpoint, state)
                tracked.write_bytes(original + b"\n// mid-build contamination\n")

            out_mid = self.root / "rust-out-mid-dirty"
            with (patch.object(package, "ROOT", repo),
                  patch.object(package._media, "LOCK", lock_path),
                  patch.object(package, "run", return_value=""),
                  patch.object(package, "rust_notices", side_effect=dirty_during_notices),
                  patch.object(sys, "argv", [
                      "package.py", "--output", str(out_mid), "--version", "0.0.67",
                      "--mode", "release", "--prepare-rust-only",
                  ])):
                with self.assertRaisesRegex(RuntimeError, "changed during Rust source preparation"):
                    package.main()
            cp_mid = json.loads((out_mid / "package-checkpoint.json").read_text(encoding="utf-8"))
            self.assertNotIn("prepared", cp_mid)
            tracked.write_bytes(original)

            # Traditional --prepare-only distribution phase also rejects a dirty Git checkout
            # before compiling or writing a checkpoint.
            sdk = self.root / "fake-sdk"
            comp = sdk / "compliance"
            (sdk / "prefix").mkdir(parents=True)
            comp.mkdir(parents=True)
            media_src = comp / "corresponding-source.tar.gz"
            media_src.write_bytes(b"media")
            (comp / "sources.lock.json").write_bytes(lock_path.read_bytes())
            lock_doc = json.loads(lock_path.read_text(encoding="utf-8"))
            (comp / "build-manifest.json").write_text(
                json.dumps({"target": "macos-arm64", "sources": lock_doc["sources"],
                            "source_archive": media_src.name,
                            "source_sha256": payload.sha256(media_src),
                            "source_date_epoch": lock_doc["source_date_epoch"], "files": {}}),
                encoding="utf-8",
            )
            tracked.write_bytes(original + b"\n// dirty prepare-only\n")
            out_prep_dirty = self.root / "dist-dirty"
            with (patch.object(package, "ROOT", repo),
                  patch.object(package._media, "LOCK", lock_path),
                  patch.object(package.sys, "platform", "darwin"),
                  patch.object(sys, "argv", [
                      "package.py", "--sdk", str(sdk), "--output", str(out_prep_dirty),
                      "--version", "0.0.67", "--mode", "local", "--prepare-only",
                  ]),
                  patch.object(package, "run") as run_mock):
                with self.assertRaisesRegex(RuntimeError, "clean"):
                    package.main()
                run_mock.assert_not_called()
                self.assertFalse(out_prep_dirty.exists())
            tracked.write_bytes(original)

    def test_write_distribution_checksums_rejects_stray_same_prefix_and_symlink_files(self):
        import package

        out = self.root / "dist-checksums"
        out.mkdir()
        artifact = "Iris-0.0.67-macos-arm64"
        zip_path = out / f"{artifact}.zip"
        dmg_path = out / f"{artifact}.dmg"
        manifest_path = out / f"{artifact}.zip.build-manifest.json"
        for p, data in ((zip_path, b"zip-bytes"), (dmg_path, b"dmg-bytes"), (manifest_path, b"{}\n")):
            p.write_bytes(data)
        # Unrelated metadata files with a different prefix must be ignored cleanly.
        (out / "package-checkpoint.json").write_text("{}\n", encoding="utf-8")

        expected = [zip_path, dmg_path, manifest_path]
        result = package.write_distribution_checksums(out, artifact, expected)
        self.assertEqual([p.name for p in result], sorted(p.name for p in expected))
        sums_before = (out / "SHA256SUMS").read_text(encoding="utf-8")
        self.assertEqual(len(sums_before.splitlines()), 3)
        self.assertNotIn("package-checkpoint.json", sums_before)

        # Counterexample 1: stray same-prefix regular file fails closed without modifying SHA256SUMS.
        stray_file = out / f"{artifact}-stray.zip"
        stray_file.write_bytes(b"stray")
        with self.assertRaisesRegex(RuntimeError, "Unexpected same-prefix files"):
            package.write_distribution_checksums(out, artifact, expected)
        self.assertEqual((out / "SHA256SUMS").read_text(encoding="utf-8"), sums_before)
        stray_file.unlink()

        # Counterexample 2: stray same-prefix directory fails closed.
        stray_dir = out / f"{artifact}-dir"
        stray_dir.mkdir()
        with self.assertRaisesRegex(RuntimeError, "Unexpected same-prefix files"):
            package.write_distribution_checksums(out, artifact, expected)
        stray_dir.rmdir()

        # Counterexample 3: stray same-prefix symlink and symlinked expected file fail closed.
        if os.name != "nt":
            stray_link = out / f"{artifact}-link"
            stray_link.symlink_to(zip_path)
            with self.assertRaisesRegex(RuntimeError, "Unexpected same-prefix files"):
                package.write_distribution_checksums(out, artifact, expected)
            stray_link.unlink()

            bad_expected = out / f"{artifact}-sym.zip"
            bad_expected.symlink_to(zip_path)
            with self.assertRaisesRegex(RuntimeError, "missing or not a regular file"):
                package.write_distribution_checksums(out, artifact, [*expected, bad_expected])
            bad_expected.unlink()

        # Counterexample 4: missing, duplicate, or out-of-directory expected paths fail closed.
        with self.assertRaisesRegex(RuntimeError, "missing or not a regular file"):
            package.write_distribution_checksums(out, artifact, [*expected, out / f"{artifact}.missing"])
        with self.assertRaisesRegex(RuntimeError, "Duplicate expected distribution file"):
            package.write_distribution_checksums(out, artifact, [*expected, zip_path])
        outside = self.root / f"{artifact}.outside"
        outside.write_bytes(b"outside")
        with self.assertRaisesRegex(RuntimeError, "outside output directory"):
            package.write_distribution_checksums(out, artifact, [*expected, outside])


if __name__ == "__main__":
    unittest.main()
