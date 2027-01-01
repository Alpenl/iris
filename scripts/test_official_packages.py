"""The six-product inventory and the two immutable distribution files have different gates."""
from contextlib import redirect_stderr, redirect_stdout
import errno
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import tempfile
import tomllib
import unittest
from unittest.mock import patch
import zipfile

if __package__:
    from . import official_packages as packages
else:
    import official_packages as packages


class OfficialPackages(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name).resolve() / "prepared"
        self.originals = packages.source.ROOT / "Resources/Plugins"

    def test_guest_does_not_package_cargos_linked_cache_or_inherit_host_flags(self):
        root = self.folder / "checkout with spaces"
        release = root / "target" / packages.legacy.TARGET / "release"
        release.mkdir(parents=True)
        inputs = packages._guest_inputs()
        relative = packages.ON_DEMAND[0][2]
        crate = "studio-document-viewer"
        name = "studio_document_viewer.wasm"
        cache = release / "cache.wasm"
        cache.write_bytes(b"cached")
        os.link(cache, release / name)
        cargo = self.folder / "cargo home"
        registry = cargo / "registry/src/local-index"
        registry.mkdir(parents=True)
        rustup = self.folder / "rustup home"
        host = dict(CARGO_HOME=str(cargo), RUSTUP_HOME=str(rustup), RUSTUP_TOOLCHAIN="stable",
                    CARGO_BUILD_BUILD_DIR=str(self.folder / "shared build"),
                    CARGO_PROFILE_RELEASE_LTO="off", CARGO_PROFILE_RELEASE_DEBUG="0", CARGO_INCREMENTAL="0",
                    RUSTFLAGS="--cfg=host", CARGO_ENCODED_RUSTFLAGS="--cfg=host")

        def build(command, **options):
            self.assertIn("--offline", command)
            self.assertIn("--locked", command)
            self.assertIn("--release", command)
            self.assertEqual(command[command.index("--target") + 1], packages.legacy.TARGET)
            self.assertEqual(command[command.index("--target-dir") + 1], root / "target")
            output = Path(command[-1].removeprefix("--emit=link="))
            self.assertEqual(output.name, name)
            self.assertFalse(output.exists())
            output.write_bytes(b"fresh")

        with (patch.dict(os.environ, host),
              patch.object(packages.subprocess, "Popen", side_effect=FileNotFoundError),
              patch.object(packages.subprocess, "run", side_effect=build) as run):
            self.assertEqual(packages._guest_wasm(root, inputs, relative, crate), b"fresh")
            env = run.call_args.kwargs["env"]
            self.assertEqual(os.environ["CARGO_PROFILE_RELEASE_LTO"], "off")
        self.assertEqual(cache.read_bytes(), b"cached")
        toolchain = tomllib.loads(inputs["rust-toolchain.toml"].decode())["toolchain"]
        self.assertEqual(env["RUSTUP_TOOLCHAIN"], toolchain["channel"])
        for key in ("CARGO_PROFILE_RELEASE_LTO", "CARGO_PROFILE_RELEASE_DEBUG", "CARGO_INCREMENTAL",
                    "CARGO_BUILD_BUILD_DIR", "RUSTFLAGS"):
            self.assertNotIn(key, env)
        flags = env["CARGO_ENCODED_RUSTFLAGS"].split("\x1f")
        self.assertNotIn("--cfg=host", flags)
        self.assertIn(f"--remap-path-prefix={root}=/iris", flags)
        self.assertIn(f"--remap-path-prefix={registry}=/cargo/deps", flags)
        self.assertIn(f"--remap-path-prefix={rustup}=/rustup", flags)

    def test_build_rejects_linked_output_host_paths_and_changed_staged_sources(self):
        inputs = packages._guest_inputs()
        relative = packages.ON_DEMAND[0][2]
        for case in ("linked", "host_path", "source_changed"):
            root = self.folder / case

            def build(command, **options):
                output = Path(command[-1].removeprefix("--emit=link="))
                output.write_bytes(str(root).encode() if case == "host_path" else b"fresh")
                if case == "linked":
                    os.link(output, root / "mirror.wasm")
                if case == "source_changed":
                    (root / "studio-document-viewer/crates/iris-api/src/lib.rs").write_bytes(b"changed")

            with (self.subTest(case=case), patch.object(packages.subprocess, "run", side_effect=build) as run,
                  patch.object(packages.subprocess, "Popen", side_effect=FileNotFoundError),
                  self.assertRaises((RuntimeError, ValueError))):
                packages._guest_wasm(root, inputs, relative, "studio-document-viewer")
            run.assert_called_once()

    def test_scratch_workspaces_bind_each_original_profile_lock_and_path_dependency(self):
        inputs = packages._guest_inputs()
        for _, identity, relative in packages.ON_DEMAND:
            with self.subTest(identity=identity):
                files = packages._guest_project(inputs, relative)
                manifest = relative + "/Cargo.toml"
                original = tomllib.loads(inputs[manifest].decode())
                workspace = tomllib.loads(files["Cargo.toml"].decode())
                self.assertEqual(workspace["profile"], original.pop("profile"))
                self.assertEqual(workspace["workspace"]["members"], [relative])
                self.assertEqual(original.pop("workspace"), {})
                self.assertEqual(tomllib.loads(files[manifest].decode()), original)
                self.assertEqual(files["Cargo.lock"], inputs[relative + "/Cargo.lock"])
                self.assertEqual(files[relative + "/plugin.json"], inputs[relative + "/plugin.json"])
                self.assertEqual(files["crates/Cargo.toml"], inputs["Cargo.toml"])
                for name, data in inputs.items():
                    if name.startswith(("crates/", relative + "/src/")):
                        self.assertEqual(files[name], data)
                with self.assertRaises(ValueError):
                    packages._guest_project(inputs | {manifest: inputs[manifest] + b"\n[workspace.extra]\n"}, relative)

    def test_candidate_failure_identifies_guest_and_stage_without_local_paths(self):
        for failure, stage in ((OSError(str(self.folder)), "build"), (b"invalid", "Wasm")):
            with (self.subTest(stage=stage), redirect_stderr(io.StringIO()) as errors,
                  patch.object(packages, "_guest_wasm", side_effect=[failure])):
                self.assertEqual(packages.main(["assemble", str(self.folder)]), 1)
                self.assertIn("studio.document-viewer", errors.getvalue())
                self.assertIn(stage, errors.getvalue())
                self.assertNotIn(str(self.folder), errors.getvalue())
                self.assertFalse(self.folder.exists())

    def test_frozen_guide_and_adapted_provider_are_packaged_independently(self):
        current = packages.bundled_candidates()
        self.assertEqual(set(current), {"iris.guides", "iris.webdav"})
        self.assertEqual(current["iris.guides"], ("0.0.7", (self.originals / "iris.guides.irisplugin").read_bytes()))
        version, archive = current["iris.webdav"]
        self.assertEqual(version, "0.0.14")
        self.assertNotEqual(archive, (self.originals / "iris.webdav.irisplugin").read_bytes())
        with zipfile.ZipFile(io.BytesIO(archive)) as package:
            self.assertEqual(sorted(package.namelist()), ["plugin.js", "plugin.json"])
            for filename in package.namelist():
                self.assertEqual(package.read(filename),
                                 (packages.source.ROOT / "plugins/bundled/webdav" / filename).read_bytes())

    def test_local_candidates_require_independent_digest_before_readback(self):
        # Exercise archive transport only. Real guest builds and installations run separately.
        with zipfile.ZipFile(self.originals / "iris.guides.irisplugin") as original:
            sample = original.read("plugin.wasm")
        with patch.object(packages, "_guest_wasm", return_value=sample):
            result = packages.assemble(self.folder)
            with self.assertRaises(ValueError):
                packages.assemble(self.folder)
        self.assertFalse(result["release_eligible"])
        self.assertEqual(len(result["packages"]), 6)
        pin = result["index_sha256"]
        with self.assertRaises(ValueError):
            packages.verify_candidates(self.folder, "0" * 64)
        with patch.object(packages, "_guest_wasm", side_effect=AssertionError("build during readback")):
            self.assertEqual(packages.verify_candidates(self.folder, pin), result)
        # Readback must bind the checked-out sources and dependency locks, even
        # when the pinned bytes in the transport directory are still intact.
        original = packages._small
        for path in ("crates/iris-api/src/lib.rs", "crates/iris-plugin-sdk/Cargo.toml",
                     *(f"{relative}/{name}" for _, _, relative in packages.ON_DEMAND
                       for name in ("src/lib.rs", "Cargo.lock", "Cargo.toml"))):
            def changed(item):
                data = original(item)
                return data + b"\n" if item == packages.source.ROOT / path else data

            with self.subTest(path=path), patch.object(packages, "_small", side_effect=changed):
                with self.assertRaises(ValueError):
                    packages.verify_candidates(self.folder, pin)
        item = self.folder / result["packages"][-1]["file"]
        archive = item.read_bytes()
        item.write_bytes(archive[:-4])
        with self.assertRaises(ValueError):
            packages.verify_candidates(self.folder, pin)
        item.write_bytes(archive)
        (self.folder / "issuer.pub").write_bytes(bytes(32))
        with self.assertRaises(ValueError):
            packages.verify_candidates(self.folder, pin)

    def command(self, *args, exit_code=0):
        # A redirected Windows pipe can still be cp1252 with Python -E -S.
        with io.TextIOWrapper(io.BytesIO(), encoding="cp1252") as output, redirect_stdout(output):
            code = packages.main([str(arg) for arg in args])
            output.flush()
            report = output.buffer.getvalue().decode("ascii")
        self.assertEqual(code, exit_code, report)
        result = json.loads(report)
        self.assertNotIn(str(self.folder), report)
        self.assertEqual(result["installable_archives"], [])
        self.assertEqual(result["readiness"], "blocked")
        self.assertEqual(len(result["products"]), 6)
        self.assertEqual(result["platform_checks"], dict.fromkeys(
            ("windows", "macos", "linux-wayland", "linux-x11"), "not_run"))
        return result

    def test_product_scope_and_static_checks_are_not_installation_authority(self):
        product = (packages.source.ROOT / "docs/PRODUCT.md").read_text(encoding="utf-8")
        section = product.split("## 第一批官方插件", 1)[1].split("## ", 1)[0]
        names = [line.split("|")[2].strip() for line in section.splitlines()
                 if line.startswith(("| 随附 |", "| 官方按需 |"))]
        result = self.command("inventory", exit_code=1)
        self.assertNotIn("error", result)
        self.assertEqual(result["index_sha256"], sha256((self.originals / "index.json").read_bytes()).hexdigest())
        self.assertEqual(len(names), len(result["products"]))
        self.assertEqual(result["static_archives"], ["iris.guides.irisplugin", "iris.webdav.irisplugin"])
        for name, row in zip(names, result["products"], strict=True):
            self.assertIn(row["product"], name)
            self.assertIn("no_verified_official_release", row["blockers"])
            if row["distribution"] == "bundled":
                self.assertIn(row["id"], name)
                self.assertIn(row["version"], name)
                self.assertEqual(row["api_version"], "0.0.9")
                self.assertEqual(row["protocol"], 2)
                self.assertEqual(row["abi"], 2)
                self.assertEqual(row["wasm_check"], "sdk_export_names_and_kinds")
                self.assertEqual(sha256((self.originals / row["file"]).read_bytes()).hexdigest(), row["sha256"])
            else:
                self.assertEqual(row["product"], name)
                self.assertIsNone(row["id"])
                self.assertIsNone(row["version"])
                self.assertNotIn("file", row)
                self.assertTrue(row["candidate_id"].startswith("studio."))
                candidate_dir = packages.source.ROOT / row["candidate_source"]
                self.assertTrue((candidate_dir / "plugin.json").is_file())
                manifest = json.loads((candidate_dir / "plugin.json").read_bytes())
                self.assertEqual(manifest["id"], row["candidate_id"])
                self.assertIn("source_id_pending", row["blockers"])
                self.assertIn("missing_archive", row["blockers"])

    def test_rejects_missing_duplicate_reassigned_and_wrong_version(self):
        index = json.loads((self.originals / "index.json").read_bytes())
        left, right = index["packages"]
        for rows in ([left], [left, left], [left, right, right],
                     [left, right | {"id": "example.culling"}],
                     [left, right | {"version": "0.0.12"}],
                     [left, right | {"file": "../iris.webdav.irisplugin"}]):
            with self.assertRaises(ValueError):
                packages._records({"packages": rows})

    def test_exact_copy_and_independent_readback_never_overwrite(self):
        result = self.command("prepare", self.folder)
        self.assertEqual({path.name for path in self.folder.iterdir()},
                         {"index.json", "iris.guides.irisplugin", "iris.webdav.irisplugin"})
        self.assertEqual(result["products"], self.command("verify", self.folder)["products"])
        for path in self.folder.iterdir():
            self.assertEqual(path.read_bytes(), (self.originals / path.name).read_bytes())
        index = self.folder / "index.json"
        changed = json.loads(index.read_bytes())
        changed["packages"][0]["version"] = "0.0.8"
        index.write_text(json.dumps(changed), encoding="utf-8")
        before = index.read_bytes()
        self.assertEqual(self.command("prepare", self.folder, exit_code=1)["error"], "fresh_output")
        result = self.command("verify", self.folder, exit_code=1)
        self.assertEqual(result["copy_issues"]["index.json"], "changed")
        self.assertEqual(result["static_archives"], [])
        self.assertEqual(index.read_bytes(), before)

    def test_archive_and_its_own_new_digest_cannot_replace_the_original(self):
        self.command("prepare", self.folder)
        index = self.folder / "index.json"
        first = self.folder / "iris.guides.irisplugin"
        second = self.folder / "iris.webdav.irisplugin"
        first.write_bytes(second.read_bytes())
        changed = json.loads(index.read_bytes())
        changed["packages"][0]["sha256"] = sha256(first.read_bytes()).hexdigest()
        index.write_text(json.dumps(changed), encoding="utf-8")
        result = self.command("verify", self.folder, exit_code=1)
        self.assertEqual(result["static_archives"], [])
        self.assertEqual(result["copy_issues"], {"index.json": "changed", first.name: "changed"})

    def test_no_partial_set_and_no_extra_examples(self):
        self.command("prepare", self.folder)
        first = self.folder / "iris.guides.irisplugin"
        extra = self.folder / "example.culling.irisplugin"
        extra.write_bytes(first.read_bytes())
        self.assertIn("directory", self.command("verify", self.folder, exit_code=1)["copy_issues"])
        extra.unlink()
        first.unlink()
        self.assertEqual(self.command("verify", self.folder, exit_code=1)["copy_issues"], {first.name: "missing"})

    def test_linked_copy_is_not_an_independent_archive(self):
        self.command("prepare", self.folder)
        first = self.folder / "iris.guides.irisplugin"
        first.unlink()
        mirror = self.folder.parent / "mirror"
        mirror.write_bytes((self.originals / first.name).read_bytes())
        try:
            os.link(mirror, first)
        except OSError as error:
            if error.errno in (errno.EPERM, errno.ENOTSUP, errno.EOPNOTSUPP):
                self.skipTest(f"Hard links unavailable: {error.errno}")
            raise
        result = self.command("verify", self.folder, exit_code=1)
        self.assertEqual(result["copy_issues"][first.name], "unreadable_or_linked")


if __name__ == "__main__":
    unittest.main()
