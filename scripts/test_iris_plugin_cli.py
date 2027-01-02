#!/usr/bin/env python3
"""Unit and CLI tests for scripts/iris-plugin.py and devtools project gates."""
import argparse
import contextlib
import hashlib
from importlib.util import module_from_spec, spec_from_file_location
import io
import json
import os
import re
import shutil
import stat
import subprocess
from pathlib import Path
import socket
import sys
import tempfile
import threading
import tomllib
import unittest
from unittest.mock import patch
import zipfile

sys.dont_write_bytecode = True

SCRIPT_DIR = Path(__file__).resolve().parent


def _load_module(name: str, path: Path):
    spec = spec_from_file_location(name, path)
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


iris_plugin = _load_module("iris_plugin_cli", SCRIPT_DIR / "iris-plugin.py")
check_project = _load_module("check_project_gate", SCRIPT_DIR / "check-project.py")
build_examples = _load_module("build_example_plugins", SCRIPT_DIR / "build-example-plugins.py")
REPO = SCRIPT_DIR.parent
EXAMPLES = REPO / "examples/plugins"
DUMMY_WASM = b"\x00asm\x01\x00\x00\x00"


def _copy_package(src: Path, dest: Path, *, wasm: bool = False) -> Path:
    """Copy only what ships in a package (manifest + assets), optionally with a stub Wasm module."""
    dest.mkdir(parents=True)
    shutil.copyfile(src / "plugin.json", dest / "plugin.json")
    if (src / "assets").is_dir():
        shutil.copytree(src / "assets", dest / "assets")
    if wasm:
        (dest / "plugin.wasm").write_bytes(DUMMY_WASM)
    return dest


def _canonical(plugin_dir: Path):
    return iris_plugin.run_canonical_validation(plugin_dir, argparse.Namespace())


def _find_node(node, node_id):
    if isinstance(node, dict):
        if node.get("id") == node_id and "kind" in node:
            return node
        children = [*node.get("children", []), *node.get("fallback", [])]
        if isinstance(node.get("item"), dict):
            children.append(node["item"])
        for child in children:
            found = _find_node(child, node_id)
            if found is not None:
                return found
    return None


def _edit_json(path: Path, mutate) -> None:
    data = json.loads(path.read_text(encoding="utf-8"))
    mutate(data)
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2), encoding="utf-8")


def _edit_node(path: Path, node_id: str, mutate) -> None:
    def apply(doc):
        node = _find_node(doc, node_id)
        assert node is not None, f"{node_id} not found in {path}"
        mutate(node)
    _edit_json(path, apply)


class IrisPluginCliTests(unittest.TestCase):
    def setUp(self):
        td = tempfile.TemporaryDirectory()
        self.addCleanup(td.cleanup)
        self.root = Path(td.name)

    def _run_cli(self, *argv: str) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = iris_plugin.main(list(argv))
        return code, out.getvalue(), err.getvalue()

    def test_init_all_three_templates_and_pack_deterministically(self):
        sdk = iris_plugin.ROOT / "crates/iris-plugin-sdk"
        for template in ("basic", "source", "theme"):
            proj = self.root / f"proj-{template}"
            pid = f"vendor.sample-{template}"
            code, out, err = self._run_cli(
                "init",
                str(proj),
                "--id",
                pid,
                "--name",
                f"Sample {template}",
                "--template",
                template,
                "--sdk-path",
                str(sdk),
                "--version",
                "0.0.23",
                "--author",
                "Test Author",
            )
            self.assertEqual(code, 0, msg=f"{template} init failed: {err}")
            self.assertIn(pid, out)

            manifest = json.loads((proj / "plugin.json").read_text(encoding="utf-8"))
            self.assertEqual(manifest["id"], pid)
            self.assertEqual(manifest["version"], "0.0.23")
            self.assertEqual(manifest["api_version"], "0.0.9")
            self.assertNotIn("viewer", manifest)
            self.assertNotIn("read_selected_resource", manifest["permissions"])
            self.assertEqual(manifest["protocol"], 2)
            self.assertEqual(manifest["abi"], 2)
            self.assertTrue((proj / ".github/workflows/release.yml").is_file())
            wf_text = (proj / ".github/workflows/release.yml").read_text(encoding="utf-8")
            self.assertIn("SHA256SUMS", wf_text)
            self.assertIn(f"{pid}-v", wf_text)

            if template == "theme":
                self.assertIsNone(manifest["entry"])
                self.assertNotIn("chrome", manifest)
                self.assertNotIn("density", manifest["theme"])
                self.assertNotIn("preferred_chrome_style", manifest["theme"])
                self.assertEqual(manifest["theme"]["danger"], "#F87171")
                self.assertFalse((proj / "Cargo.toml").exists())
            else:
                self.assertEqual(manifest["entry"], "plugin.wasm")
                self.assertTrue((proj / "rust-toolchain.toml").is_file())
                cargo = tomllib.loads((proj / "Cargo.toml").read_text(encoding="utf-8"))
                self.assertEqual(cargo["dependencies"]["iris-plugin-sdk"]["path"], "vendor/iris-plugin-sdk")
                for crate in ("iris-api", "iris-plugin-sdk"):
                    vendored = tomllib.loads((proj / "vendor" / crate / "Cargo.toml").read_text(encoding="utf-8"))
                    self.assertEqual(vendored["package"]["version"], iris_plugin.SCAFFOLD_PINS[crate])
                self.assertTrue(iris_plugin.compatible_api(manifest["api_version"]))
                self.assertEqual(cargo["lib"]["crate-type"], ["cdylib", "rlib"])
                lib_rs = (proj / "src/lib.rs").read_text(encoding="utf-8")
                self.assertIn("MockHost", lib_rs)
                self.assertIn("export_typed_plugin!", lib_rs)
                self.assertNotIn("HostCommand::SetStatus ", lib_rs)
                if template == "basic":
                    self.assertIn("HostCommand::SetStatuses", lib_rs)
                else:
                    self.assertIn("SourceErrorKind::NotFound", lib_rs)
                # Supply a valid minimal Wasm module for --no-build packaging.
                (proj / "plugin.wasm").write_bytes(iris_plugin.WASM_MAGIC + b"\x00")

            # Add an asset file and verify deterministic packaging & SHA256SUMS.
            (proj / "assets").mkdir()
            (proj / "assets/info.txt").write_text("hello asset\n", encoding="utf-8", newline="\n")

            out_a = self.root / f"dist-{template}-a"
            out_b = self.root / f"dist-{template}-b"
            dev_stage = self.root / f"dev-{template}"
            code_a, stdout_a, stderr_a = self._run_cli(
                "pack", str(proj), "--out", str(out_a), "--no-build", "--dev-dir", str(dev_stage)
            )
            self.assertEqual(code_a, 0, msg=f"pack failed for {template}: {stderr_a}")
            code_b, _, stderr_b = self._run_cli("pack", str(proj), "--out", str(out_b), "--no-build")
            self.assertEqual(code_b, 0, msg=f"second pack failed for {template}: {stderr_b}")

            archive_name = f"{pid}-v0.0.23.irisplugin"
            bytes_a = (out_a / archive_name).read_bytes()
            bytes_b = (out_b / archive_name).read_bytes()
            self.assertEqual(bytes_a, bytes_b, "packed .irisplugin archives must be byte-for-byte deterministic")

            expected_sha = hashlib.sha256(bytes_a).hexdigest()
            sums = (out_a / "SHA256SUMS").read_text(encoding="utf-8")
            self.assertEqual(sums, f"{expected_sha}  {archive_name}\n")
            parsed = json.loads(stdout_a)
            self.assertEqual(parsed["sha256"], expected_sha)
            self.assertEqual(parsed["validation"], iris_plugin.VERIFIED)

            with zipfile.ZipFile(out_a / archive_name) as zf:
                infos = zf.infolist()
                names = [i.filename for i in infos]
                expected_names = (
                    ["assets/info.txt", "plugin.json"]
                    if template == "theme"
                    else ["assets/info.txt", "plugin.json", "plugin.wasm"]
                )
                self.assertEqual(names, expected_names)
                for info in infos:
                    self.assertEqual(info.compress_type, zipfile.ZIP_STORED)
                    self.assertEqual(info.date_time, (1980, 1, 1, 0, 0, 0))
                    self.assertEqual(info.create_system, 3)
                    self.assertEqual(info.external_attr, 0o100644 << 16)

            self.assertTrue((dev_stage / "plugin.json").is_file())
            self.assertTrue((dev_stage / "assets/info.txt").is_file())
            self.assertEqual((dev_stage / "plugin.wasm").is_file(), template != "theme")

    def test_dependencies_are_checked_by_both_packers(self):
        pkg = _copy_package(EXAMPLES / "deep-cinema", self.root / "deep-cinema")
        src = pkg / "plugin.json"
        manifest = json.loads(src.read_text(encoding="utf-8"))
        dep = dict(id="vendor.notes", github_spec="vendor/notes", feature="Save notes",
                   min_version="0.2.0", contract=dict(id="notes.append", version=1))
        manifest.update(dependencies=[dep], delivery_contracts=[dict(id="media.link", version=1)])
        src.write_text(json.dumps(manifest), encoding="utf-8")
        iris_plugin.validate_manifest(manifest)
        self.assertEqual(_canonical(pkg).status, iris_plugin.VERIFIED)
        for change in [dict(api_version="0.1.5"), dict(dependencies=[dict(dep, id=manifest["id"].upper())]),
                       dict(dependencies=[dict(dep, github_spec="owner/repo#v1")]),
                       dict(dependencies=[dict(dep, feature="a\ufeff")]),
                       dict(dependencies=[dict(dep, min_version="10.02.3")]),
                       dict(dependencies=[dict(dep, required=True)]),
                       dict(dependencies=[dep, dict(dep, id=dep["id"].upper())]),
                       dict(delivery_contracts=[dict(id="x", version=True)])]:
            with self.subTest(change=change):
                bad = dict(manifest, **change)
                src.write_text(json.dumps(bad), encoding="utf-8")
                with self.assertRaises(ValueError):
                    iris_plugin.validate_manifest(bad)
                self.assertEqual(_canonical(pkg).status, iris_plugin.REJECTED)

    def test_manifest_fields_match_the_serialized_api_and_every_example(self):
        # Each of these deny_unknown_fields structs currently uses unrenamed public fields.
        api = SCRIPT_DIR.parent / "crates/iris-api/src"
        types = {
            "plugin": ("v2/manifest.rs", "Manifest"),
            "viewer": ("v2/viewer.rs", "ViewerSpec"),
            "network": ("v2/manifest.rs", "NetworkDeclaration"),
            "host_rule": ("v2/manifest.rs", "HostRule"),
            "sources": ("v2/source.rs", "SourceDescriptor"),
            "commands": ("manifest.rs", "CommandSpec"),
            "source_provider": ("manifest.rs", "SourceProviderSpec"),
            "theme": ("workbench.rs", "UiThemeSpec"),
            "theme.shell": ("workbench.rs", "UiShellSpec"),
            "preset": ("preset.rs", "PresetSpec"),
            "preset.layout": ("preset.rs", "PresetLayoutSpec"),
            "preset.playback": ("preset.rs", "PresetPlaybackSpec"),
            "workbench": ("workbench_view.rs", "WorkbenchSpec"),
            "workbench.window": ("workbench_view.rs", "WorkbenchWindowSpec"),
            "workbench.auxiliary": ("workbench_view.rs", "AuxiliaryWindowSpec"),
            "locales": ("i18n.rs", "PluginLocalesSpec"),
            "subtitle_transfer": ("v2/enhance.rs", "SubtitleTransferSpec"),
            "dock_panels": ("panel.rs", "DockPanelSpec"),
            "component_slots": ("v2/manifest.rs", "ComponentSlotSpec"),
            "auto_rules": ("v2/manifest.rs", "AutoRuleSpec"),
            "dependencies": ("v2/dependency.rs", "PluginDependency"),
            "delivery_contracts": ("v2/dependency.rs", "DeliveryContract"),
        }
        self.assertEqual(iris_plugin.MANIFEST_FIELDS.keys(), types.keys())
        for section, (path, name) in types.items():
            with self.subTest(section=section):
                body = (api / path).read_text(encoding="utf-8").split("pub struct " + name + " {", 1)[1].split("\n}", 1)[0]
                fields = set(re.findall(r"(?m)^\s*pub (\w+):", body))
                self.assertEqual(set(iris_plugin.MANIFEST_FIELDS[section].split()), fields)
        root = SCRIPT_DIR.parent
        for template in [*root.glob("examples/plugins/*/plugin.json"), *root.glob("crates/iris-plugin-*/plugin.json")]:
            with self.subTest(template=template):
                iris_plugin.validate_manifest(json.loads(template.read_bytes()), allow_official=True)

    def test_generated_release_and_local_packer_reject_the_same_invalid_manifests(self):
        project = self.root / "declarative"
        code, _, err = self._run_cli("init", str(project), "--id", "vendor.strict", "--name", "Strict",
                                     "--template", "theme")
        self.assertEqual(code, 0, err)
        packer = project / ".github/iris-plugin.py"
        self.assertEqual(packer.read_bytes(), (SCRIPT_DIR / "iris-plugin.py").read_bytes())
        self.assertIn(".github/iris-plugin.py pack . --release",
                      (project / ".github/workflows/release.yml").read_text())
        path = project / "plugin.json"
        base = json.loads(path.read_bytes())
        for extra, key in [
            ({"theme": {"future_palette_hint": "#112233"}}, "future_palette_hint"),
            ({"theme": {"density": "compact"}}, "density"),
            ({"theme": {"shell": {"titlebar": "hidden"}}}, "titlebar"),
            ({"preset": {"name": "x", "layout": {"chrome_style": "floating"}}}, "chrome_style"),
            ({"preset": {"name": "x", "layout": {"dock_style": "dual_row"}}}, "dock_style"),
            ({"commands": [{"id": "x", "title": "X", "future": 1}]}, "future"),
            ({"api_version": "0.0.1"}, "api_version"),
        ]:
            with self.subTest(key=key):
                path.write_text(json.dumps(base | extra), encoding="utf-8")
                code, _, err = self._run_cli("pack", str(project), "--no-build")
                self.assertNotEqual(code, 0)
                self.assertIn(key, err)
                self.assertFalse((project / "dist").exists())
        result = subprocess.run([sys.executable, "-B", packer, "pack", ".", "--release"], cwd=project,
                                capture_output=True, text=True, encoding="utf-8", errors="replace")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("api_version", result.stderr)
        self.assertFalse((project / "dist").exists())
        path.write_text(json.dumps(base), encoding="utf-8")
        subprocess.run([sys.executable, "-B", packer, "pack", ".", "--release"], cwd=project,
                       capture_output=True, check=True)
        self.assertTrue((project / "dist/SHA256SUMS").is_file())

    def test_init_refuses_other_versions_but_can_still_read_historical_packages(self):
        for version in ("0.1.0", "1.2.3", "0.0.4-preview", "0.0.03"):
            with self.subTest(version=version):
                self.assertNotEqual(self._run_cli("init", str(self.root / version), "--template", "theme",
                                    "--id", "vendor.demo", "--name", "Demo", "--version", version)[0], 0)
                self.assertFalse((self.root / version).exists())
        iris_plugin.validate_manifest({"id": "vendor.demo", "name": "Demo", "version": "1.2.3",
                                       "protocol": 2, "abi": 2, "api_version": iris_plugin.PLUGIN_API_VERSION,
                                       "entry": None, "permissions": ["ui_theme"], "theme": {}})

    def test_scaffold_cargo_pins_and_manifest_minimum_are_independent(self):
        packages = {"iris-api": {"version": "0.0.9"}, "iris-plugin-sdk": {"version": "0.0.10"}}
        pins = {"iris-api": "0.0.9", "iris-plugin-sdk": "0.0.10"}
        check_project.check_scaffold_pins(packages, pins)
        for crate in pins:
            with self.subTest(crate=crate), self.assertRaisesRegex(AssertionError, crate):
                check_project.check_scaffold_pins(packages, pins | {crate: "0.0.8"})
        plain = {"id": "vendor.demo", "name": "Demo", "version": "0.0.1", "protocol": 2, "abi": 2,
                 "api_version": "0.0.3", "entry": None, "permissions": ["ui_theme"], "theme": {}}
        iris_plugin.validate_manifest(plain)
        with self.assertRaisesRegex(ValueError, "api_version"):
            iris_plugin.validate_manifest(plain | {"theme": {"direction": "rtl"}})
        with self.assertRaisesRegex(ValueError, "api_version"):
            iris_plugin.validate_manifest(plain | {"api_version": "0.0.999999"})

    def test_checkout_validator_has_no_network_retry(self):
        with patch.dict(iris_plugin._CHECKOUT_VALIDATOR, clear=True), \
                patch.object(iris_plugin.shutil, "which", return_value="cargo"), \
                patch.object(iris_plugin.subprocess, "run",
                             return_value=subprocess.CompletedProcess([], 101, "", "empty cache")) as run:
            exe, reason = iris_plugin._build_checkout_validator()
        self.assertIsNone(exe)
        self.assertEqual(run.call_count, 1)
        self.assertIn("--offline", run.call_args.args[0])
        self.assertIn("--locked", run.call_args.args[0])
        self.assertIn("empty cache", reason)
        self.assertIn("--prepare", reason)

    def test_external_wasm_build_always_uses_cargo_lock_and_offline_toolchain(self):
        plugin = self.root / "member"
        plugin.mkdir()
        (self.root / "Cargo.toml").write_text('[workspace]\nmembers = ["member"]\n')
        (plugin / "Cargo.toml").write_text('[package]\nname = "sample"\nversion = "0.0.1"\n')
        (plugin / "src").mkdir()
        (plugin / "src/lib.rs").touch()
        tree = ["cargo", "tree", "--offline", "--locked", "--manifest-path", plugin / "Cargo.toml"]
        env = dict(os.environ, RUSTUP_AUTO_INSTALL="0")
        self.assertNotEqual(subprocess.run(tree, cwd=REPO, capture_output=True, env=env).returncode, 0)
        with patch.dict(os.environ, RUSTUP_AUTO_INSTALL="1"):
            os.environ.pop("CARGO_TARGET_DIR", None)
            failed = subprocess.CalledProcessError(101, "cargo")
            with patch.object(iris_plugin.subprocess, "run", side_effect=failed) as run:
                with self.assertRaises(subprocess.CalledProcessError):
                    iris_plugin._build_or_find_wasm(plugin, release=True, no_build=False)
            run.assert_called_once()
            self.assertFalse((plugin / "Cargo.lock").exists())
            self.assertIn("--locked", run.call_args.args[0])
            self.assertIn("--offline", run.call_args.args[0])
            self.assertTrue(run.call_args.kwargs["check"])
            self.assertEqual(run.call_args.kwargs["env"]["RUSTUP_AUTO_INSTALL"], "0")

            (self.root / "Cargo.lock").write_text('version = 4\n\n[[package]]\nname = "sample"\nversion = "0.0.1"\n')
            subprocess.run(tree, cwd=REPO, capture_output=True, check=True, env=env)

            def build(cmd, *, cwd, check, env):
                self.assertEqual(cwd, plugin)
                self.assertTrue(check)
                self.assertIn("--locked", cmd)
                self.assertIn("--offline", cmd)
                self.assertEqual(env["RUSTUP_AUTO_INSTALL"], "0")
                target = Path(cmd[cmd.index("--target-dir") + 1])
                output = target / "wasm32-unknown-unknown/release/sample.wasm"
                output.parent.mkdir(parents=True)
                output.write_bytes(DUMMY_WASM)

            with patch.object(iris_plugin.subprocess, "run", side_effect=build):
                self.assertEqual(iris_plugin._build_or_find_wasm(plugin, release=True, no_build=False), DUMMY_WASM)

    def test_author_publication_rejects_branch_before_checkout_and_keeps_tag_push_read_only(self):
        workflow = iris_plugin._render_release_workflow("vendor.demo", wasm=False)
        package, publish = workflow.split("\n  publish:\n")
        manual = "github.event_name == 'workflow_dispatch' && inputs.publish_release"
        self.assertIn(f"    if: {manual} && github.ref_type == 'tag'\n", publish)
        guard = package.split("actions/checkout@", 1)[0]
        self.assertIn(f"        if: {manual}\n", guard)
        script = guard.split("        run: |\n", 1)[1].split("\n      - ", 1)[0]
        self.assertIn("GITHUB_REF_TYPE", script)
        self.assertIn("exit 1", script)

    @unittest.skipUnless(shutil.which("bash"), "release workflow tag guard shell check requires bash")
    def test_author_publication_tag_guard_shell_gate(self):
        workflow = iris_plugin._render_release_workflow("vendor.demo", wasm=False)
        package, _ = workflow.split("\n  publish:\n")
        guard = package.split("actions/checkout@", 1)[0]
        script = guard.split("        run: |\n", 1)[1].split("\n      - ", 1)[0]
        bash = shutil.which("bash")
        self.assertIsNotNone(bash)
        for kind, ref, expected in (("branch", "main", 1), ("branch", "v0.0.1", 1),
                                    ("tag", "v0.0.01", 1), ("tag", "v0.0.1", 0)):
            with self.subTest(kind=kind, ref=ref):
                result = subprocess.run([bash, "-c", script], capture_output=True,
                                        env=dict(os.environ, GITHUB_REF_TYPE=kind, GITHUB_REF_NAME=ref))
                self.assertEqual(result.returncode, expected, result.stderr)

    def test_author_workflow_verifies_before_upload_and_separates_publishing(self):
        for template in iris_plugin.TEMPLATES:
            project = self.root / template
            code, _, err = self._run_cli("init", str(project), "--template", template, "--id",
                                          "vendor.demo", "--name", "Demo")
            self.assertEqual(code, 0, err)
            workflow = (project / ".github/workflows/release.yml").read_text(encoding="utf-8")
            with self.subTest(template=template):
                package, sep, publish = workflow.partition("\n  publish:\n")
                self.assertTrue(sep)
                self.assertIn("pull_request:", package)
                for step in workflow.split("\n      - name: ")[1:]:
                    self.assertIn("\n        run:", step.split("\n      - ", 1)[0])
                self.assertIn("contents: read", package)
                self.assertNotIn("contents: write", package)
                self.assertIn("persist-credentials: false", package)
                self.assertIn("pack . --release --require-verified", package)
                self.assertLess(package.index('check "$archive" --require-verified'),
                                package.index("actions/upload-artifact@"))
                self.assertIn("needs: package", publish)
                self.assertNotIn("github.event_name == 'push'", publish)
                self.assertIn("github.event_name == 'workflow_dispatch'", publish)
                self.assertIn("inputs.publish_release", publish)
                self.assertIn("default: false", package)
                self.assertIn("cargo build --offline --locked", package)
                self.assertIn("cargo fetch --locked", package)
                self.assertIn("^v0[.]0[.]", publish)
                self.assertIn("github.ref_type == 'tag'", publish)
                self.assertIn("contents: write", publish)
                self.assertNotIn("checkout@", publish)
                self.assertNotIn("iris-plugin.py", publish)
                self.assertIn("needs.package.outputs.sha256", publish)
                self.assertLess(publish.index("sha256sum"), publish.index("gh release create"))
                for ref in re.findall(r"uses: (\S+)", workflow):
                    self.assertRegex(ref, r"@[0-9a-f]{40}$")

                build = project if template in iris_plugin.WASM_TEMPLATES else project / ".github/validator"
                lock = build / "Cargo.lock"
                self.assertTrue(lock.is_file())
                toolchain = tomllib.loads((build / "rust-toolchain.toml").read_text())
                self.assertEqual(toolchain["toolchain"]["channel"], iris_plugin.PINNED_TOOLCHAIN)
                if template in iris_plugin.WASM_TEMPLATES:
                    self.assertIn("cargo test --offline --locked", package)
                if template in ("basic", "theme"):
                    # Use the checkout toolchain without asking rustup to add a guest target.
                    cmd = ["cargo", "tree", "--offline", "--locked", "--manifest-path", build / "Cargo.toml"]
                    subprocess.run(cmd, cwd=REPO, check=True, stdout=subprocess.DEVNULL)
                    lock.unlink()
                    self.assertNotEqual(subprocess.run(cmd, cwd=REPO, capture_output=True).returncode, 0)
                    if template == "basic":
                        with patch.object(iris_plugin.subprocess, "run") as run, self.assertRaises(FileNotFoundError):
                            iris_plugin._build_or_find_wasm(project, release=True, no_build=False)
                        self.assertIn("--locked", run.call_args.args[0])
                        self.assertIn("--offline", run.call_args.args[0])
                for crate in ("iris-api", "iris-plugin-sdk"):
                    manifest = tomllib.loads((build / "vendor" / crate / "Cargo.toml").read_text())
                    self.assertEqual(manifest["package"]["version"], iris_plugin.SCAFFOLD_PINS[crate])
                self.assertTrue((build / "vendor/LICENSE-MIT").is_file())
                validator = Path("iris-plugin-sdk/examples/validate-manifest.rs")
                original = iris_plugin.ROOT / "crates" / validator
                for source in [original, *original.with_suffix("").glob("*.rs")]:
                    self.assertEqual((build / "vendor" / source.relative_to(iris_plugin.ROOT / "crates")).read_bytes(),
                                     source.read_bytes())

    def test_generated_workbench_requires_actual_validator_for_release_candidate(self):
        project = self.root / "detached"
        code, _, err = self._run_cli("init", str(project), "--template", "workbench",
                                      "--id", "vendor.demo", "--name", "Demo")
        self.assertEqual(code, 0, err)
        pack = [sys.executable, "-B", ".github/iris-plugin.py", "pack", ".", "--release",
                "--require-verified"]
        env = dict(os.environ, IRIS_PLUGIN_VALIDATOR="", PATH="")
        result = subprocess.run(pack, cwd=project, capture_output=True, env=env)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"IRIS-RELEASE-001: UNVERIFIED", result.stderr)
        self.assertFalse((project / "dist").exists())

        validator, reason = iris_plugin._build_checkout_validator()
        self.assertIsNotNone(validator, reason)
        pack += ["--validator", str(validator)]
        view = project / "assets/player.json"
        good = view.read_bytes()
        view.write_bytes(b"{}")
        result = subprocess.run(pack, cwd=project, capture_output=True, env=env)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"canonical validation rejected", result.stderr)
        self.assertFalse((project / "dist").exists())
        view.write_bytes(good)
        result = subprocess.run(pack, cwd=project, capture_output=True, env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        candidate = json.loads(result.stdout)
        self.assertEqual(candidate["validation"], iris_plugin.VERIFIED)
        archive = project / candidate["archive"]
        self.assertEqual(candidate["sha256"], hashlib.sha256(archive.read_bytes()).hexdigest())
        with zipfile.ZipFile(archive) as package:
            self.assertFalse(any(p.startswith((".github/", "vendor/")) for p in package.namelist()))

    @unittest.skipUnless(
        os.name != "nt" and all(shutil.which(tool) for tool in ("bash", "cmp", "sha256sum")),
        "release publish shell gate requires POSIX bash, cmp, and sha256sum",
    )
    def test_generated_workbench_publish_shell_gate_verifies_tag_and_checksum(self):
        # Exercise the generated Ubuntu publish gate without a token or any network access.
        project = self.root / "publish-gate"
        code, _, err = self._run_cli("init", str(project), "--template", "workbench",
                                      "--id", "vendor.demo", "--name", "Demo")
        self.assertEqual(code, 0, err)
        dist = project / "dist"
        dist.mkdir()
        archive = dist / "vendor.demo-v0.0.1.irisplugin"
        payload = b"verified-release-archive"
        archive.write_bytes(payload)
        expected = hashlib.sha256(payload).hexdigest()
        (dist / "SHA256SUMS").write_text(f"{expected}  {archive.name}\n", encoding="utf-8")
        workflow = (project / ".github/workflows/release.yml").read_text(encoding="utf-8")
        publish = workflow.split("\n  publish:\n", 1)[1].split("run: |\n", 1)[1]
        script = 'gh() { echo mock-release; }\n' + publish
        release_env = dict(os.environ, EXPECTED=expected, GITHUB_REF_NAME="v0.0.1",
                           GITHUB_REPOSITORY="vendor/demo")
        for case in ("verified", "wrong-tag", "modified"):
            with self.subTest(case=case):
                if case == "modified":
                    archive.write_bytes(b"changed after validation")
                tag = "v0.0.2" if case == "wrong-tag" else "v0.0.1"
                attempt = subprocess.run(["bash", "-c", script], cwd=dist,
                                         env=dict(release_env, GITHUB_REF_NAME=tag), capture_output=True)
                self.assertEqual(attempt.returncode == 0, case == "verified", attempt.stderr)
                self.assertEqual(b"mock-release" in attempt.stdout, case == "verified")

    def test_config_scaffold_without_sdk_stays_local_and_reports_missing_ci_validator(self):
        project = self.root / "local-theme"
        with patch.object(iris_plugin, "ROOT", self.root / "outside-checkout"):
            code, _, err = self._run_cli("init", str(project), "--template", "theme",
                                          "--id", "vendor.demo", "--name", "Demo")
        self.assertEqual(code, 0, err)
        self.assertIn("--sdk-path", err)
        self.assertFalse((project / ".github/validator").exists())
        self.assertIn("--require-verified", (project / ".github/workflows/release.yml").read_text())

    def test_init_and_pack_reject_reserved_iris_namespace_and_invalid_ids(self):
        for bad_id in ("iris.official", "IRIS.Sneaky", "bad..id", "-leading", "trailing-", "has space", "vendor.CON", "a" * 65):
            code, _, err = self._run_cli(
                "init", str(self.root / "bad"), f"--id={bad_id}", "--name", "Bad", "--template", "basic"
            )
            self.assertNotEqual(code, 0, msg=f"expected rejection for id {bad_id!r}")
            self.assertTrue(err.strip())

        # Also verify `pack` rejects reserved iris.* manifests directly.
        evil = self.root / "evil-official"
        evil.mkdir()
        (evil / "plugin.json").write_text(
            json.dumps({
                "id": "iris.hijack",
                "name": "Hijack",
                "version": "1.0.0",
                "api_version": iris_plugin.PLUGIN_API_VERSION,
                "protocol": 2,
                "abi": 2,
                "entry": "plugin.wasm",
            }),
            encoding="utf-8",
        )
        (evil / "plugin.wasm").write_bytes(iris_plugin.WASM_MAGIC)
        code, _, err = self._run_cli("pack", str(evil), "--no-build")
        self.assertNotEqual(code, 0)
        self.assertIn("iris.*", err)

    def test_pack_enforces_wasm_magic_sizes_paths_and_symlinks(self):
        proj = self.root / "bad-wasm"
        proj.mkdir()
        (proj / "plugin.json").write_text(
            json.dumps({
                "id": "vendor.badwasm",
                "name": "Bad Wasm",
                "version": "0.1.0",
                "api_version": iris_plugin.PLUGIN_API_VERSION,
                "protocol": 2,
                "abi": 2,
                "entry": "plugin.wasm",
            }),
            encoding="utf-8",
        )
        (proj / "plugin.wasm").write_bytes(b"not-wasm")
        code, _, err = self._run_cli("pack", str(proj), "--no-build")
        self.assertNotEqual(code, 0)
        self.assertIn("magic", err.lower())

        # Fix Wasm, add invalid Windows reserved filename in assets/.
        (proj / "plugin.wasm").write_bytes(iris_plugin.WASM_MAGIC)
        (proj / "assets").mkdir()
        (proj / "assets/CON.txt").write_bytes(b"bad")
        code, _, _ = self._run_cli("pack", str(proj), "--no-build")
        self.assertNotEqual(code, 0)
        (proj / "assets/CON.txt").unlink()

        # Verify archive path validator directly.
        for bad_path in ("../escape", "assets/../x", "assets\\sub", "assets/foo.", "other.txt", "assets/NUL.png"):
            with self.assertRaises(ValueError):
                iris_plugin.validate_archive_path(bad_path)

        # Symlink inside assets/ is rejected when the account can create symlinks.
        if hasattr(os, "symlink"):
            outside = self.root / "secret.txt"
            outside.write_text("top-secret", encoding="utf-8")
            try:
                os.symlink(outside, proj / "assets/leak.txt")
            except OSError as exc:
                if os.name == "nt" and getattr(exc, "winerror", None) == 1314:
                    pass
                else:
                    raise
            else:
                code, _, err = self._run_cli("pack", str(proj), "--no-build")
                self.assertNotEqual(code, 0)
                self.assertIn("symlink", err.lower())

    def test_reload_and_open_send_commands_over_unix_control_socket(self):
        if os.name == "nt":
            self.skipTest("Unix domain socket transport test")
        sock_path = self.root / "iris-ctl.sock"
        received: list[str] = []

        server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.addCleanup(server.close)
        server.bind(str(sock_path))
        server.listen(4)

        def accept_two():
            for _ in range(3):
                conn, _ = server.accept()
                with conn:
                    data = conn.recv(4096).decode("utf-8")
                    received.append(data)

        t = threading.Thread(target=accept_two, daemon=True)
        t.start()

        dev_dir = self.root / "my dev dir"
        dev_dir.mkdir()

        code1, _, err1 = self._run_cli("reload", "vendor.live", "--control", str(sock_path))
        self.assertEqual(code1, 0, msg=err1)
        code2, _, err2 = self._run_cli("reload", "vendor.live", str(dev_dir), "--control", str(sock_path))
        self.assertEqual(code2, 0, msg=err2)
        code3, _, err3 = self._run_cli("open", str(dev_dir), "--control", str(sock_path))
        self.assertEqual(code3, 0, msg=err3)

        t.join(timeout=5)
        self.assertEqual(
            received,
            [
                "plugin_reload vendor.live\n",
                f"plugin_reload vendor.live {dev_dir.resolve()}\n",
                f"plugin_dev_open {dev_dir.resolve()}\n",
            ],
        )

        # Rejects iris.* and missing endpoint.
        code_bad, _, _ = self._run_cli("reload", "iris.webdav", "--control", str(sock_path))
        self.assertNotEqual(code_bad, 0)

    def test_wasm_template_build_inputs_are_portable_and_match_the_selected_api(self):
        proj = self.root / "standalone-plugin"
        args = ["init", str(proj), "--id", "vendor.standalone", "--name", "Standalone"]
        with patch.object(iris_plugin, "ROOT", self.root / "outside-checkout"):
            code, _, err = self._run_cli(*args)
            self.assertNotEqual(code, 0)
            self.assertIn("--sdk-path", err)
        code, _, err = self._run_cli(*args)
        self.assertEqual(code, 0, err)
        moved = proj.rename(self.root / "other-runner")
        cargo = tomllib.loads((moved / "Cargo.toml").read_text(encoding="utf-8"))
        guest = moved / cargo["dependencies"]["iris-plugin-sdk"]["path"]
        self.assertTrue(guest.is_relative_to(moved))
        for name in ("iris-api", "iris-plugin-sdk"):
            snapshot = guest.parent / name
            original = iris_plugin.ROOT / "crates" / name
            for path in (original / "Cargo.toml", *(original / "src").rglob("*.rs")):
                self.assertEqual((snapshot / path.relative_to(original)).read_bytes(), path.read_bytes())
            self.assertFalse((snapshot / "target").exists())
        self.assertTrue((guest.parent / "LICENSE-MIT").is_file())

    def test_check_devtools_gates_keeps_dev_sideload_a_runtime_setting(self):
        valid_pkgs = {
            "iris": {"features": {"devtools": ["iris-core/devtools", "iris-app/devtools"]}},
            "iris-core": {"features": {"devtools": []}},
            "iris-app": {"features": {"devtools": ["iris-core/devtools"]}},
            "iris-plugin-host": {"features": {"test-support": []}},
        }
        valid_pkgs.update({name: {"features": {}} for name in ("iris-media", "iris-mpv", "iris-base")})
        check_project.check_devtools_gates(valid_pkgs, check_project.ROOT)

        bad_host = {
            **valid_pkgs,
            "iris-plugin-host": {"features": {"devtools": []}},
        }
        with self.assertRaisesRegex(AssertionError, "iris-plugin-host must not define a devtools feature"):
            check_project.check_devtools_gates(bad_host, check_project.ROOT)

        with self.assertRaisesRegex(AssertionError, "missing devtools cfg gate"):
            check_project.check_control_gate("crates/iris-app/src/model/debug.rs",
                                             "impl AppModel<Session> { pub fn debug_mpv_command() {} }")

    def test_declarative_types_and_enums_match_the_api(self):
        api = SCRIPT_DIR.parent / "crates/iris-api/src"
        source = "\n".join((api / name).read_text(encoding="utf-8") for name in ("workbench.rs", "preset.rs"))
        non_optional = set()
        enums = set()
        for section, name in (("theme", "UiThemeSpec"), ("theme.shell", "UiShellSpec"),
                              ("preset", "PresetSpec"), ("preset.layout", "PresetLayoutSpec"),
                              ("preset.playback", "PresetPlaybackSpec")):
            body = source.split(f"pub struct {name} {{", 1)[1].split("\n}", 1)[0]
            fields = {}
            for key, kind in re.findall(r"(?m)^\s*pub (\w+): (.+),$", body):
                if kind.startswith("Option<"):
                    kind = kind[7:-1]
                else:
                    non_optional.add(f"{section}.{key}")
                fields[key] = kind
                if f"pub enum {kind} {{" in source:
                    enums.add(kind)
            self.assertEqual(iris_plugin.UI_FIELD_TYPES[section], fields, section)
        self.assertEqual(iris_plugin.UI_NON_OPTIONAL, non_optional)
        self.assertEqual(iris_plugin.UI_ENUMS.keys(), enums)
        for name, values in iris_plugin.UI_ENUMS.items():
            if name == "PresetThemeSpec":
                ids = source.split("pub const BUILTIN_THEME_IDS:", 1)[1].split(";", 1)[0]
                expected = ["self", *re.findall(r'"(\w+)"', ids)]
            else:
                body = source.split(f"pub enum {name} {{", 1)[1].split("\n}", 1)[0]
                variants = re.findall(r"(?m)^\s*(\w+),$", body)
                expected = [re.sub(r"(?<!^)([A-Z])", r"_\1", v).lower() for v in variants]
            self.assertCountEqual(values, expected, name)

    def test_validate_manifest_checks_declarative_types_and_preserves_optional_nulls(self):
        base = {"id": "vendor.ui", "name": "UI", "version": "1", "protocol": 2, "abi": 2,
                "api_version": iris_plugin.PLUGIN_API_VERSION, "entry": None, "permissions": ["ui_theme"]}
        iris_plugin.validate_manifest(base | {"theme": {}, "preset": None})
        iris_plugin.validate_manifest(base | {"theme": None, "preset": {"name": "Study", "layout": None}})
        iris_plugin.validate_manifest(base | {
            "theme": {"mode": None, "icons": {}, "shell": {"hide_dividers": False, "dock_margin": None}},
            "preset": {"name": "Study", "layout": {"theme": " self ", "window_size": [960, 540.5]},
                       "playback": {"on_eof": None, "speed": 1, "aspect": "ratio16x9", "sub_pos": 80,
                                    "audio_eq_preset": "late_night", "volume_boost": False}},
        })
        for section, key, value in [
            ("theme", "mode", "oled_future"), ("theme", "mode", 123), ("theme", "accent", 0),
            ("theme", "icons", None), ("theme", "icons", {"play": 4}), ("theme", "row_height", True),
            ("theme.shell", "hide_dividers", 0), ("theme.shell", "dock_margin", "8"),
            ("preset", "name", None), ("preset.layout", "theme", "plugin:other"),
            ("preset.layout", "fit_window_to_video", "off"), ("preset.layout", "sidebar_mode", "plugins"),
            ("preset.layout", "window_size", [900]), ("preset.layout", "window_size", [900, False]),
            ("preset.playback", "on_eof", "future_mode"), ("preset.playback", "aspect", "16:9"),
            ("preset.playback", "audio_channels", 1), ("preset.playback", "speed", True),
            ("preset.playback", "seek_step", float("inf")), ("preset.playback", "sub_pos", 80.0),
            ("preset.playback", "sub_pos", 2**63), ("preset.playback", "sub_back_opacity", 256),
            ("preset.playback", "single_click_pause", 1),
        ]:
            with self.subTest(section=section, key=key, value=value):
                manifest = base | {"theme": {}, "preset": {"name": "Study"}}
                target = manifest
                for part in section.split("."):
                    target = target.setdefault(part, {})
                target[key] = value
                with self.assertRaisesRegex(ValueError, re.escape(f"{section}.{key}")):
                    iris_plugin.validate_manifest(manifest)

    def test_standalone_theme_pack_checks_values_without_rust(self):
        project = self.root / "standalone-theme"
        code, _, err = self._run_cli("init", str(project), "--id", "vendor.theme", "--name", "Theme",
                                     "--template", "theme")
        self.assertEqual(code, 0, err)
        path = project / "plugin.json"
        base = json.loads(path.read_bytes())
        for mode in ("oled_future", "light"):
            path.write_text(json.dumps(base | {"theme": {"mode": mode}}), encoding="utf-8")
            result = subprocess.run([sys.executable, "-B", ".github/iris-plugin.py", "pack", ".", "--release"],
                                    cwd=project, env={**os.environ, "PATH": ""}, capture_output=True, text=True,
                                    encoding="utf-8", errors="replace")
            if mode == "light":
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertTrue((project / "dist/SHA256SUMS").is_file())
                # Outside an Iris checkout there is no canonical validator: never a verified pass.
                self.assertEqual(json.loads(result.stdout)["validation"], iris_plugin.UNVERIFIED)
                self.assertIn("UNVERIFIED", result.stderr)
            else:
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("theme.mode", result.stderr)
                self.assertFalse((project / "dist").exists())

    def test_dock_panel_schema(self):
        path = SCRIPT_DIR.parent / "examples/plugins/notes/plugin.json"
        notes = json.loads(path.read_bytes())
        spec = notes["dock_panels"][0]
        iris_plugin.validate_manifest(notes)
        for patch in ({"api_version": "0.1.3"}, {"permissions": []},
                      {"subscribe_events": ["text_area"]}, {"dock_panels": [spec, spec]},
                      {"dock_panels": [spec | {"default_edge": "center"}]},
                      {"dock_panels": [spec | {"arbitrary": 42}]}):
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                iris_plugin.validate_manifest(notes | patch)

    def test_media_audio_requires_api_entry_and_state(self):
        notes = json.loads((SCRIPT_DIR.parent / "examples/plugins/notes/plugin.json").read_bytes())
        manifest = notes | {"permissions": ["ui_dock_panel", "read_state", "read_media_audio", "net_http"]}
        iris_plugin.validate_manifest(manifest)
        for patch in ({"api_version": "0.1.4"},
                      {"permissions": ["ui_dock_panel", "read_media_audio"]}):
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                iris_plugin.validate_manifest(manifest | patch)

    def test_local_files_are_exact_home_paths(self):
        notes = json.loads((SCRIPT_DIR.parent / "examples/plugins/notes/plugin.json").read_bytes())
        manifest = notes | {"permissions": ["ui_dock_panel", "read_local_files"],
                            "local_files": ["~/.demo/auth.json"]}
        iris_plugin.validate_manifest(manifest)
        for patch in ({"api_version": "0.1.4"}, {"permissions": ["ui_dock_panel"]}, {"local_files": []},
                      {"local_files": ["~/a", "~/a"]}, {"local_files": "~/a"}, {"local_files": ["/etc/passwd"]},
                      {"local_files": ["~/../x"]}, {"local_files": ["~/a/*"]}, {"local_files": ["~/a\\b"]}):
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                iris_plugin.validate_manifest(manifest | patch)

    def test_notebook_service_is_bound_to_permission_and_version(self):
        manifest = json.loads((SCRIPT_DIR.parent / "examples/plugins/study/plugin.json").read_bytes())
        panel = manifest["dock_panels"][0]
        grants = manifest["permissions"]
        for patch in ({"api_version": "0.1.3"}, {"permissions": grants + ["net_http"]},
                      {"permissions": [g for g in grants if g != "transcribe_audio"]},
                      {"dock_panels": [panel | {"speech": None}]}):
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                iris_plugin.validate_manifest(manifest | patch)
        for endpoint in ("http://127.0.0.1:80/asr", "http://example.org/test",
                         "https://user@example.org/test", "https://example.org/../test",
                         "https://example.org:65536/test", "https://example.org/asr?key=abc"):
            speech = panel["speech"] | {"endpoint": endpoint}
            with self.subTest(endpoint=endpoint), self.assertRaises(ValueError):
                iris_plugin.validate_manifest(manifest | {"dock_panels": [panel | {"speech": speech}]})

    def test_minimum_api_is_independent_of_app_and_sdk_patch_versions(self):
        self.assertEqual(iris_plugin.PLUGIN_API_VERSION, "0.0.10")
        for required in ("0.0.3", *(f"0.1.{patch}" for patch in range(9)), "0.0.9", "0.0.10"):
            self.assertTrue(iris_plugin.compatible_api(required), required)
        for required in ("0.0.2", *(f"0.0.{patch}" for patch in range(4, 9)), "0.1.9", "0.0.11", "0.0.010"):
            self.assertFalse(iris_plugin.compatible_api(required), required)
        self.assertFalse(iris_plugin.compatible_api("0.0.10", "0.1.8"))
        for required in ("0.0.3", "0.1.0", "0.1.8", "0.0.9"):
            self.assertTrue(iris_plugin.compatible_api(required, "0.0.9"))
        for required in ("0.0.4", "0.0.8", "0.1.9", "0.0.10"):
            self.assertFalse(iris_plugin.compatible_api(required, "0.0.9"))
        self.assertFalse(iris_plugin.compatible_api("0.0.9", "0.1.8"))
        for required in ("0.0.3", "0.1.0", "0.1.1"):
            self.assertTrue(iris_plugin.compatible_api(required, "0.1.1"))
        for required in ("0.0.2", "0.0.4", "0.1.2", "0.2.0", "0.01.0", None):
            self.assertFalse(iris_plugin.compatible_api(required, "0.1.1"))

    def test_viewer_minimum_entry_and_permission_must_agree(self):
        base = dict(id="vendor.viewer", name="Reader", version="0.0.1", protocol=2, abi=2,
                    api_version="0.0.10", entry="plugin.wasm")
        viewer = {"experiment": 1, "extensions": ["demo"]}
        grants = ["read_selected_resource"]
        valid = dict(base, viewer=viewer, permissions=grants)
        iris_plugin.validate_manifest(valid)
        iris_plugin.validate_manifest(valid | {"subscribe_events": ["content"],
                                                "permissions": grants + ["ui_sidebar"]})
        with self.assertRaisesRegex(ValueError, "viewer requires a plugin.wasm entry"):
            iris_plugin.validate_manifest(dict(valid, entry=None))
        # An event subscription is not a declaration or a grant.
        legacy = dict(base, api_version="0.0.9", subscribe_events=["viewer_input"])
        iris_plugin.validate_manifest(legacy)
        self.assertNotIn("viewer", legacy)
        self.assertNotIn("permissions", legacy)
        for invalid in (dict(base, viewer=viewer), dict(base, permissions=grants), dict(legacy, viewer=None),
                        dict(legacy, permissions=grants), dict(valid, viewer=None),
                        dict(valid, permissions=grants * 2), dict(valid, permissions=["read_state"]),
                        dict(valid, permissions=["ui_sidebar"], subscribe_events=["content"]),
                        dict(valid, permissions=["ui_sidebar", "net_http", "upload_selection"],
                             subscribe_events=["content"]),
                        dict(valid, permissions=["read_local_files"], local_files=["~/allowed.txt"]),
                        dict(valid, entry=None, theme={}, permissions=grants + ["ui_theme"]),
                        dict(valid, entry="other.wasm"), dict(valid, protocol=1), dict(valid, abi=1),
                        *(dict(valid, api_version=v) for v in ("0.0.3", "0.1.8", "0.0.9", "0.0.11"))):
            with self.subTest(manifest=invalid), self.assertRaises(ValueError):
                iris_plugin.validate_manifest(invalid)

    def test_viewer_static_match_rules_are_bounded(self):
        base = dict(id="vendor.viewer", name="Reader", version="0.0.1", protocol=2, abi=2,
                    api_version="0.0.10", entry="plugin.wasm", permissions=["read_selected_resource"])
        extensions = ["a" * 16, *(str(i) for i in range(15))]
        minimal = {"experiment": 1, "magic_hex": "00"}
        for spec in (minimal, dict(minimal, extensions=[]), {"experiment": 1, "extensions": extensions},
                     {"experiment": 1, "extensions": ["abc"], "magic_hex": None},
                     dict(minimal, extensions=extensions, magic_hex="af" * 32)):
            iris_plugin.validate_manifest(dict(base, viewer=spec))
        for spec in (
            None, False, [], {}, {"extensions": ["demo"]}, {"experiment": 1}, dict(minimal, path="file"),
            *(dict(minimal, experiment=bad) for bad in (True, 1.0, "1", 0, 2, None)),
            *(dict(minimal, extensions=bad) for bad in (
                None, "txt", [1], [[]], ["a", "a"], ["TXT"], [".txt"], ["a/b"], ["t-1"], ["文件"],
                [""], ["a" * 17], extensions + ["extra"])),
            *(dict(minimal, extensions=["other"], magic_hex=bad)
              for bad in (False, 12, [], "", "f", "00ff0", "AB", "gg", "00 ", "0x01", "00" * 33)),
            {"experiment": 1, "extensions": [], "magic_hex": None},
        ):
            with self.subTest(spec=spec), self.assertRaisesRegex(ValueError, "viewer"):
                iris_plugin.validate_manifest(dict(base, viewer=spec))

    def test_viewer_sdk_example_offline_package_and_rejection(self):
        project = _copy_package(REPO / "crates/iris-plugin-sdk/examples/viewer", self.root / "reader", wasm=True)
        path = project / "plugin.json"
        original = path.read_bytes()
        manifest = json.loads(original)
        self.assertEqual(manifest["api_version"], "0.0.10")
        self.assertEqual(manifest["permissions"], ["read_selected_resource"])
        self.assertTrue(manifest["viewer"]["magic_hex"])
        code, out, err = self._run_cli("pack", str(project), "--no-build", "--no-verify")
        self.assertEqual(code, 0, err)
        result = json.loads(out)
        self.assertEqual(result["validation"], iris_plugin.UNVERIFIED)
        self.assertTrue(result["experimental"])
        self.assertEqual(result["viewer"], manifest["viewer"])
        archive = Path(result["archive"])
        with zipfile.ZipFile(archive) as package:
            self.assertEqual(set(package.namelist()), {"plugin.json", "plugin.wasm"})
            self.assertEqual(json.loads(package.read("plugin.json")), manifest)
        self.assertEqual(path.read_bytes(), original)
        code, out, err = self._run_cli("check", str(archive), "--no-verify", "--require-verified")
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["validation"], iris_plugin.UNVERIFIED)
        self.assertEqual(json.loads(out)["viewer"], manifest["viewer"])
        for invalid in (dict(manifest, api_version="0.0.9"), dict(manifest, permissions=[])):
            with self.subTest(manifest=invalid):
                path.write_text(json.dumps(invalid), encoding="utf-8")
                code, _, err = self._run_cli("pack", str(project), "--no-build", "--no-verify")
                self.assertNotEqual(code, 0)
                self.assertIn("viewer", err)
                self.assertEqual(hashlib.sha256(archive.read_bytes()).hexdigest(), result["sha256"])

    def test_viewer_archive_requires_exact_entry_and_unique_fields_without_validator(self):
        raw = (REPO / "crates/iris-plugin-sdk/examples/viewer/plugin.json").read_bytes()
        theme = (EXAMPLES / "amber-dial/plugin.json").read_bytes()
        duplicate = raw.replace(b'"experiment":', b'"experiment":1,"experiment":')
        self.assertNotEqual(duplicate, raw)
        path = self.root / "invalid.irisplugin"
        for parts, reason in (
            ({"plugin.json": raw}, "plugin.wasm"),
            ({"plugin.json": theme, "plugin.wasm": DUMMY_WASM}, "plugin.wasm"),
            ({"plugin.json": duplicate, "plugin.wasm": DUMMY_WASM}, "duplicate field"),
        ):
            with self.subTest(reason=reason):
                iris_plugin._write_archive(path, parts)
                code, _, err = self._run_cli("check", str(path), "--no-verify")
                self.assertNotEqual(code, 0)
                self.assertIn(reason, err)

    def test_pre_viewer_sdk_manifests_stay_unchanged_in_archives(self):
        for api in ("0.0.3", "0.0.9"):
            with self.subTest(api=api):
                source = REPO / "tests/fixtures/sdk" / api / "plugin.json"
                raw = source.read_bytes()
                manifest = json.loads(raw)
                self.assertEqual(manifest["api_version"], api)
                iris_plugin.validate_manifest(manifest)
                self.assertEqual(manifest, json.loads(raw))
                path = self.root / f"legacy-{api}.irisplugin"
                iris_plugin._write_archive(path, {"plugin.json": raw, "plugin.wasm": DUMMY_WASM})
                before = path.read_bytes()
                code, out, err = self._run_cli("check", str(path), "--no-verify")
                self.assertEqual(code, 0, err)
                result = json.loads(out)
                self.assertEqual(result["version"], manifest["version"])
                self.assertEqual(result["validation"], iris_plugin.UNVERIFIED)
                self.assertNotIn("experimental", result)
                self.assertNotIn("viewer", result)
                self.assertEqual(path.read_bytes(), before)

    def test_content_events_and_file_upload_require_explicit_grants(self):
        manifest = {
            "id": "vendor.content", "name": "Content", "version": "0.1.0",
            "protocol": 2, "abi": 2, "api_version": "0.1.3", "entry": "plugin.wasm",
            "subscribe_events": ["content"], "permissions": ["ui_sidebar"],
        }
        upload = ["ui_modal", "net_http", "upload_selection"]
        iris_plugin.validate_manifest(manifest)
        iris_plugin.validate_manifest({**manifest, "permissions": upload})
        for changes in (
            {"api_version": "0.1.2"},
            {"entry": None},
            {"permissions": []},
            {"permissions": ["ui_sidebar", "upload_selection"]},
            {"permissions": upload, "subscribe_events": []},
            {"subscribe_events": ["content", "content"]},
            {"subscribe_events": ["bad event"]},
        ):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                iris_plugin.validate_manifest({**manifest, **changes})

    def test_validate_manifest_allows_declarative_preset_only_package(self):
        preset_only = {
            "id": "vendor.study-presets",
            "name": "Study Presets",
            "version": "1.0.0",
            "api_version": iris_plugin.PLUGIN_API_VERSION,
            "protocol": 2,
            "abi": 2,
            "entry": None,
            "permissions": [],
            "preset": {
                "name": "Focus",
                "layout": {"directory_open": False},
            },
        }
        iris_plugin.validate_manifest(preset_only)

        legacy_plural = {**preset_only, "presets": [{"id": "focus", "name": "Focus"}]}
        with self.assertRaisesRegex(ValueError, "presets"):
            iris_plugin.validate_manifest(legacy_plural)

        retired_chrome = {**preset_only, "chrome": {"titlebar": "hidden"}}
        with self.assertRaises(ValueError) as ctx:
            iris_plugin.validate_manifest(retired_chrome)
        self.assertIn("chrome", str(ctx.exception))
        self.assertNotIn("preferred_chrome_style", str(ctx.exception))

        for bad_api in (None, "", "1", "01.0.0", "0.0.2-alpha"):
            invalid = {**preset_only, "api_version": bad_api}
            if bad_api is None:
                invalid.pop("api_version")
            with self.assertRaisesRegex(ValueError, "api_version"):
                iris_plugin.validate_manifest(invalid)

        empty_decl = {
            "id": "vendor.empty-decl",
            "name": "Empty",
            "version": "1.0.0",
            "api_version": iris_plugin.PLUGIN_API_VERSION,
            "protocol": 2,
            "abi": 2,
            "entry": None,
            "permissions": [],
        }
        with self.assertRaisesRegex(ValueError, "must define 'theme', 'preset', 'workbench', or 'component_slots'"):
            iris_plugin.validate_manifest(empty_decl)
        iris_plugin.validate_manifest(empty_decl | {"workbench": {"view": "assets/main.json"}})
        iris_plugin.validate_manifest(empty_decl | {"component_slots": [
            {"id": "card", "slot_kind": "media.tools", "view": "assets/card.json", "title": None}]})
        with self.assertRaisesRegex(ValueError, "workbench.window"):
            iris_plugin.validate_manifest(empty_decl | {"workbench": {"view": "assets/main.json",
                                                                      "window": {"chrome": "none"}}})

    def test_known_capabilities_match_the_api(self):
        source = (REPO / "crates/iris-api/src/v2/manifest.rs").read_text(encoding="utf-8")
        body = source.split("pub enum Capability {", 1)[1].split("\n}", 1)[0]
        variants = re.findall(r"(?m)^\s*(\w+),$", body)
        expected = {re.sub(r"(?<!^)([A-Z])", r"_\1", v).lower() for v in variants}
        self.assertEqual(iris_plugin.KNOWN_CAPABILITIES, expected)
        self.assertIn("read_chapters", expected)
        self.assertIn("subtitle_translate", expected)
        self.assertIn("read_selected_resource", expected)

    def test_canonical_validator_accepts_every_positive_example(self):
        # Exercise the same complete manifest set as the example packer.
        cases = [
            (path.parent, bool(json.loads(path.read_bytes()).get("entry")), False)
            for path in sorted(EXAMPLES.glob("*/plugin.json"))
        ]
        cases += [
            (REPO / "crates/iris-plugin-guides", True, True),
            (REPO / "crates/iris-plugin-webdav", True, True),
            (REPO / "crates/iris-plugin-sdk/examples/viewer", True, False),
        ]
        reports = {}
        for src, wasm, official in cases:
            with self.subTest(example=src.name):
                pkg = _copy_package(src, self.root / src.name, wasm=wasm)
                argv = ["check", str(pkg), "--no-build", "--require-verified"]
                if official:
                    argv.append("--allow-official")
                code, out, err = self._run_cli(*argv)
                self.assertEqual(code, 0, msg=f"{src.name}: {err}")
                result = json.loads(out)
                self.assertEqual(result["validation"], iris_plugin.VERIFIED)
                self.assertTrue(result["report"]["ok"])
                self.assertEqual(result["report"]["api_version"], iris_plugin.PLUGIN_API_VERSION)
                reports[src.name] = result["report"]

        dial = reports["amber-dial"]["derived_scope"]
        self.assertEqual(dial["region_ids"], ["marks"])
        self.assertEqual(dial["auxiliary_targets"], ["lyrics"])
        self.assertFalse(dial["has_viewport"])
        self.assertEqual(set(dial["views"]), {"assets/player.json", "assets/lyrics.json"})
        self.assertTrue({"seek_absolute", "open_previous", "open_next", "toggle_mute",
                         "cycle_playback_mode", "set_volume"} <= set(dial["actions"]))
        self.assertTrue({"playback.position", "playback.duration", "playback.paused",
                         "playback.mode", "playback.volume", "playback.muted"} <= set(dial["bindings"]))
        self.assertEqual(reports["amber-dial"]["plugin"]["permissions"], [])
        self.assertEqual(reports["amber-dial-marks"]["plugin"]["permissions"], ["read_chapters"])
        desk = reports["playback-desk"]["derived_scope"]
        self.assertIsNone(reports["playback-desk"]["plugin"]["entry"])
        self.assertEqual(reports["playback-desk"]["plugin"]["permissions"], [])
        self.assertTrue(desk["has_viewport"])
        self.assertEqual(desk["auxiliary_targets"], ["notes"])
        self.assertEqual(set(desk["views"]), {"assets/desk.json", "assets/notes.json"})
        self.assertTrue({"play_group", "play_from_beginning", "resume_entry", "queue_next",
                         "replace_queue", "choose_variant", "choose_playback_mode", "cancel_group",
                         "retry_stream"} <= set(desk["actions"]))
        self.assertTrue({"playback.list", "playback.group_progress", "playback.timed_text",
                         "playback.variant", "media.creator", "media.collection", "media.cover",
                         "item.creator", "item.unavailable_reason", "audio.levels", "audio.spectrum",
                         "audio.codec", "audio.sample_rate", "audio.channels", "audio.bitrate",
                         "audio.format", "audio.bit_depth"} <= set(desk["bindings"]))
        notes = desk["views"]["assets/notes.json"]
        self.assertFalse(notes["has_viewport"])
        self.assertEqual(notes["actions"], [])
        self.assertIn("playback.timed_text", notes["bindings"])
        self.assertNotIn("playback.list", notes["bindings"])
        # A missing optional translation provider does not fail static validation.
        cinema = reports["deep-cinema"]["derived_scope"]
        self.assertTrue(cinema["has_viewport"])
        self.assertEqual(cinema["slot_accepts"], ["media.tools"])
        self.assertIn("translate_track", cinema["actions"])
        self.assertTrue({"media.sources", "source.entries", "item.thumbnail"} <= set(cinema["bindings"]))
        self.assertIsNone(reports["cinema-ui"]["derived_scope"])

        # Same relative icon path, distinct bytes: packages never share assets by name.
        self.assertNotEqual((EXAMPLES / "amber-dial/assets/play.svg").read_bytes(),
                            (EXAMPLES / "deep-cinema/assets/play.svg").read_bytes())

    def test_declarative_examples_pack_with_assets_and_archives_reverify(self):
        for name in ("amber-dial", "deep-cinema", "playback-desk"):
            with self.subTest(example=name):
                pkg = _copy_package(EXAMPLES / name, self.root / name)
                code, out, err = self._run_cli("pack", str(pkg), "--out", str(self.root / f"dist-{name}"))
                self.assertEqual(code, 0, err)
                packed = json.loads(out)
                self.assertEqual(packed["validation"], iris_plugin.VERIFIED)
                self.assertIn("assets/play.svg", packed["entries"])
                self.assertNotIn("plugin.wasm", packed["entries"])
                code, out, err = self._run_cli("check", packed["archive"], "--require-verified")
                self.assertEqual(code, 0, err)
                self.assertEqual(json.loads(out)["validation"], iris_plugin.VERIFIED)

    def test_playback_scope_requires_current_api_only_when_used(self):
        pkg = _copy_package(EXAMPLES / "playback-desk", self.root / "scope")
        _edit_json(pkg / "plugin.json", lambda m: m.update(workbench={"view": "assets/desk.json"}))
        path = pkg / "assets/desk.json"
        base = {"kind": "flow", "children": [
            {"kind": "text", "bind": "media.title"},
            {"kind": "button", "id": "play", "action": "toggle_playback", "label": {"value": "Play"}},
        ]}
        path.write_text(json.dumps(base), encoding="utf-8")
        for version in ("0.0.3", "0.1.0", "0.1.1", "0.1.2"):
            with self.subTest(version=version):
                _edit_json(pkg / "plugin.json", lambda m: m.update(api_version=version))
                validation = _canonical(pkg)
                self.assertEqual(validation.status, iris_plugin.VERIFIED, validation.report)
        for node in (
            {"kind": "playback_list"}, {"kind": "media_cover", "size": 80},
            {"kind": "timed_text"}, {"kind": "audio_levels"}, {"kind": "audio_spectrum"},
            {"kind": "text", "bind": "audio.sample_rate"},
            {"kind": "button", "action": "play_group", "label": {"value": "Start"}},
        ):
            with self.subTest(node=node):
                doc = base | {"children": [*base["children"], node | {"id": "extended"}]}
                path.write_text(json.dumps(doc), encoding="utf-8")
                rejected = _canonical(pkg)
                self.assertEqual(rejected.status, iris_plugin.REJECTED, rejected.report)
                self.assertIn("playback_api_version", {d["code"] for d in rejected.report["diagnostics"]})

    def test_canonical_validator_and_pack_reject_contract_violations(self):
        dial, cinema = "amber-dial", "deep-cinema"
        cases = [
            ("dangling settings_command_id", dial, "plugin.json",
             lambda p: _edit_json(p / "plugin.json", lambda m: m.update(settings_command_id="missing_cmd")),
             {"file": "plugin.json", "field": "settings_command_id"}),
            ("dangling open_auxiliary target", dial, "assets/player.json",
             lambda p: _edit_node(p / "assets/player.json", "show-lyrics", lambda n: n.update(target="lyrics2")),
             {"code": "unknown_auxiliary_target", "object_id": "show-lyrics"}),
            ("dangling pages.start", cinema, "assets/cinema.json",
             lambda p: _edit_json(p / "assets/cinema.json", lambda d: d.update(start="missing_page")),
             {"code": "unknown_pages_start", "object_id": "cinema"}),
            ("two viewports in one layout", cinema, "assets/cinema.json",
             lambda p: _edit_node(p / "assets/cinema.json", "player",
                                  lambda n: n["children"].insert(1, {"kind": "viewport", "id": "screen2"})),
             {"code": "duplicate_viewport", "object_id": "player"}),
            ("item.name outside list/grid", dial, "assets/player.json",
             lambda p: _edit_node(p / "assets/player.json", "title", lambda n: n.update(bind="item.name")),
             {"code": "item_binding_outside_template", "object_id": "title"}),
            ("duplicate interactive id", dial, "assets/player.json",
             lambda p: _edit_node(p / "assets/player.json", "transport", lambda n: n.update(id="position")),
             {"code": "duplicate_id"}),
            ("unknown binding", dial, "assets/player.json",
             lambda p: _edit_node(p / "assets/player.json", "title", lambda n: n.update(bind="media.artist")),
             {"code": "schema", "file": "assets/player.json"}),
            ("button with seek_absolute", dial, "assets/player.json",
             lambda p: _edit_node(p / "assets/player.json", "transport", lambda n: n.update(action="seek_absolute")),
             {"code": "button_seek_absolute", "object_id": "transport"}),
            ("playback controls below minimum API", dial, "assets/player.json",
             lambda p: _edit_json(p / "plugin.json", lambda m: m.update(api_version="0.1.2")),
             {"code": "playback_api_version"}),
            ("oversized playback cover", "playback-desk", "assets/desk.json",
             lambda p: _edit_node(p / "assets/desk.json", "cover", lambda n: n.update(size=161)),
             {"code": "cover_size", "object_id": "cover"}),
            ("second playback list", "playback-desk", "assets/desk.json",
             lambda p: _edit_node(p / "assets/desk.json", "album",
                                  lambda n: n["children"].append({"kind": "playback_list", "id": "another"})),
             {"code": "playlist_context"}),
            ("auxiliary queue control", "playback-desk", "assets/notes.json",
             lambda p: _edit_node(p / "assets/notes.json", "summary",
                                  lambda n: n["children"].append({"kind": "button", "id": "replace",
                                                                  "action": "replace_queue", "label": {"value": "Q"}})),
             {"code": "playback_control_context", "object_id": "replace"}),
            ("auxiliary playback list", "playback-desk", "assets/notes.json",
             lambda p: _edit_node(p / "assets/notes.json", "summary",
                                  lambda n: n["children"].append({"kind": "playback_list", "id": "queue"})),
             {"code": "playlist_context"}),
            ("audio samples in item", "playback-desk", "assets/desk.json",
             lambda p: _edit_node(p / "assets/desk.json", "entries",
                                  lambda n: n.update(item={"kind": "audio_levels", "id": "meter"})),
             {"code": "media_view_context"}),
            ("button with set_volume", dial, "assets/player.json",
             lambda p: _edit_node(p / "assets/player.json", "transport", lambda n: n.update(action="set_volume")),
             {"code": "button_set_volume", "object_id": "transport"}),
            ("volume on a dial", dial, "assets/player.json",
             lambda p: _edit_node(p / "assets/player.json", "position",
                                  lambda n: n.update(bind="playback.volume", action="set_volume")),
             {"code": "invalid_range_shape", "object_id": "position"}),
            ("time formatted volume", dial, "assets/player.json",
             lambda p: _edit_node(p / "assets/player.json", "level", lambda n: n.update(format="time")),
             {"code": "invalid_playback_format", "object_id": "level"}),
            ("zero arc sweep", dial, "assets/player.json",
             lambda p: _edit_node(p / "assets/player.json", "position", lambda n: n["shape"].update(sweep_deg=0.0)),
             {"code": "invalid_geometry", "object_id": "position"}),
            ("non-positive step", dial, "assets/player.json",
             lambda p: _edit_node(p / "assets/player.json", "position", lambda n: n.update(step=0.0)),
             {"code": "invalid_geometry", "object_id": "position"}),
            ("unknown view key", dial, "assets/player.json",
             lambda p: _edit_node(p / "assets/player.json", "position", lambda n: n.update(glow=True)),
             {"file": "assets/player.json", "field": "glow"}),
            ("unknown manifest key", dial, "plugin.json",
             lambda p: _edit_json(p / "plugin.json", lambda m: m["workbench"].update(theme="amber")),
             {"file": "plugin.json", "field": "theme"}),
            ("missing default locale key", dial, "assets/player.json",
             lambda p: _edit_node(p / "assets/player.json", "transport",
                                  lambda n: n.update(label={"message_key": "dial.missing"})),
             {"code": "missing_locale_key", "object_id": "transport"}),
            ("unsafe svg icon", dial, "assets/play.svg",
             lambda p: (p / "assets/play.svg").write_text(
                 '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><script>x()</script></svg>'),
             {"code": "unsafe_svg", "file": "assets/play.svg"}),
        ]
        for label, base, culprit, mutate, expected in cases:
            with self.subTest(case=label):
                pkg = _copy_package(EXAMPLES / base, self.root / re.sub(r"\W+", "-", label))
                mutate(pkg)
                validation = _canonical(pkg)
                self.assertEqual(validation.status, iris_plugin.REJECTED, label)
                diagnostics = validation.report["diagnostics"]
                self.assertTrue(
                    any(all(d.get(k) == v for k, v in expected.items()) for d in diagnostics),
                    f"{label}: expected {expected} in {diagnostics}",
                )
                for diag in diagnostics:
                    self.assertEqual(set(diag), {"file", "object_id", "field", "code", "reason", "hint"})
                    self.assertTrue(diag["reason"] and diag["hint"])

                code, _, err = self._run_cli("pack", str(pkg))
                self.assertNotEqual(code, 0, label)
                self.assertIn(culprit, err, label)
                for key, value in expected.items():
                    if key != "code":
                        self.assertIn(value, err, label)
                self.assertFalse((pkg / "dist").exists(), f"{label}: rejected package must not be written")

        # The dangling settings command is reported by the CLI `check` with file + field.
        pkg = _copy_package(EXAMPLES / dial, self.root / "check-settings")
        _edit_json(pkg / "plugin.json", lambda m: m.update(settings_command_id="missing_cmd"))
        code, out, err = self._run_cli("check", str(pkg))
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["validation"], iris_plugin.REJECTED)
        self.assertRegex(err, r"plugin\.json \[example\.amber-dial\] settings_command_id: invalid settings command")

    def test_workbench_template_init_check_pack_end_to_end(self):
        proj = self.root / "wb"
        with patch.object(iris_plugin, "_scaffold_sdk", side_effect=AssertionError("no SDK for workbench")):
            code, out, err = self._run_cli("init", str(proj), "--id", "vendor.dial", "--name", "Dial",
                                           "--template", "workbench", "--version", "0.0.2")
        self.assertEqual(code, 0, err)
        self.assertIn("vendor.dial", out)
        self.assertFalse((proj / "Cargo.toml").exists())
        self.assertFalse((proj / "vendor").exists())
        manifest = json.loads((proj / "plugin.json").read_text(encoding="utf-8"))
        self.assertIsNone(manifest["entry"])
        self.assertEqual(manifest["permissions"], [])
        self.assertEqual(manifest["api_version"], "0.0.9")
        self.assertNotIn("viewer", manifest)
        self.assertNotIn("read_selected_resource", manifest["permissions"])
        self.assertEqual(manifest["workbench"]["view"], "assets/player.json")
        workflow = (proj / ".github/workflows/release.yml").read_text(encoding="utf-8")
        self.assertNotIn("rustup", workflow)

        code, out, err = self._run_cli("check", str(proj), "--require-verified")
        self.assertEqual(code, 0, err)
        checked = json.loads(out)
        self.assertEqual(checked["validation"], iris_plugin.VERIFIED)
        self.assertTrue(checked["report"]["derived_scope"]["has_viewport"])

        archives = []
        for run in ("a", "b"):
            code, out, err = self._run_cli("pack", str(proj), "--out", str(self.root / f"wb-{run}"))
            self.assertEqual(code, 0, err)
            packed = json.loads(out)
            self.assertEqual(packed["validation"], iris_plugin.VERIFIED)
            self.assertEqual(packed["entries"], ["assets/locales/en.json", "assets/locales/zh-Hans.json",
                                                 "assets/play.svg", "assets/player.json", "plugin.json"])
            archives.append(Path(packed["archive"]).read_bytes())
        self.assertEqual(archives[0], archives[1])
        code, _, err = self._run_cli("check", str(self.root / "wb-a/vendor.dial-v0.0.2.irisplugin"))
        self.assertEqual(code, 0, err)

    def test_unverified_is_explicit_when_validation_is_disabled_or_unavailable(self):
        pkg = _copy_package(EXAMPLES / "amber-dial", self.root / "dial")
        code, out, err = self._run_cli("check", str(pkg), "--no-verify")
        self.assertEqual(code, 0, err)
        self.assertEqual(json.loads(out)["validation"], iris_plugin.UNVERIFIED)
        self.assertIn("UNVERIFIED", err)
        code, _, err = self._run_cli("check", str(pkg), "--no-verify", "--require-verified")
        self.assertEqual(code, 1)
        self.assertIn("IRIS-RELEASE-001: UNVERIFIED", err)
        code, out, err = self._run_cli("pack", str(pkg), "--no-verify", "--out", str(self.root / "dist"))
        self.assertEqual(code, 0, err)
        self.assertEqual(json.loads(out)["validation"], iris_plugin.UNVERIFIED)
        code, _, err = self._run_cli("pack", str(pkg), "--no-verify", "--require-verified",
                                     "--out", str(self.root / "dist-required"))
        self.assertNotEqual(code, 0)
        self.assertFalse((self.root / "dist-required").exists())

        with patch.object(iris_plugin, "ROOT", self.root / "not-a-checkout"), \
                patch.dict(iris_plugin._CHECKOUT_VALIDATOR, clear=True), \
                patch.dict(os.environ, {"IRIS_PLUGIN_VALIDATOR": ""}):
            code, out, err = self._run_cli("check", str(pkg))
        self.assertEqual(code, 0, err)
        result = json.loads(out)
        self.assertEqual(result["validation"], iris_plugin.UNVERIFIED)
        self.assertIsNone(result["report"])
        self.assertIn("not inside an Iris checkout", result["reason"])

    @unittest.skipIf(os.name == "nt", "shebang-based fake validator executables")
    def test_explicit_validator_and_iris_check_archive_entry_points(self):
        pkg = _copy_package(EXAMPLES / "amber-dial", self.root / "dial")
        fake = self.root / "fake-validator"
        fake.write_text(
            f"#!{sys.executable}\n"
            "import json, sys\n"
            "assert sys.argv[1] == '--dir'\n"
            "print(json.dumps({'ok': False, 'api_version': '0.1.0', 'diagnostics': [{'file': 'plugin.json',"
            " 'object_id': None, 'field': 'name', 'code': 'fake', 'reason': 'fake rejection', 'hint': 'h'}]}))\n"
            "sys.exit(1)\n",
            encoding="utf-8",
        )
        fake.chmod(0o755)
        code, out, err = self._run_cli("check", str(pkg), "--validator", str(fake))
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(out)["validator"], str(fake))
        self.assertIn("fake rejection", err)

        fake_iris = self.root / "iris"
        fake_iris.write_text(
            f"#!{sys.executable}\n"
            "import json, sys, zipfile\n"
            "assert sys.argv[1] == '--check-plugin-archive'\n"
            "names = zipfile.ZipFile(sys.argv[2]).namelist()\n"
            "assert 'plugin.json' in names and 'assets/player.json' in names, names\n"
            "print(json.dumps({'ok': True, 'api_version': '0.1.0', 'derived_scope': None}))\n",
            encoding="utf-8",
        )
        fake_iris.chmod(0o755)
        code, out, err = self._run_cli("check", str(pkg), "--iris-bin", str(fake_iris))
        self.assertEqual(code, 0, err)
        self.assertEqual(json.loads(out)["validation"], iris_plugin.VERIFIED)

        broken = self.root / "broken-validator"
        broken.write_text(f"#!{sys.executable}\nimport sys\nprint('not json')\nsys.exit(0)\n", encoding="utf-8")
        broken.chmod(0o755)
        code, _, err = self._run_cli("check", str(pkg), "--validator", str(broken))
        self.assertEqual(code, 1)
        self.assertIn("failed", err)

    def test_check_archive_rejects_traversal_symlinks_and_missing_manifest(self):
        manifest = (EXAMPLES / "amber-dial/plugin.json").read_bytes()

        def make(name, entries):
            path = self.root / name
            with zipfile.ZipFile(path, "w") as zf:
                for entry_name, data, mode in entries:
                    info = zipfile.ZipInfo(entry_name, (1980, 1, 1, 0, 0, 0))
                    info.external_attr = mode << 16
                    zf.writestr(info, data)
            return path

        regular = stat.S_IFREG | 0o644
        for name, entries, needle in [
            ("traversal.irisplugin", [("plugin.json", manifest, regular), ("../evil.txt", b"x", regular)], "evil"),
            ("symlink.irisplugin", [("plugin.json", manifest, regular),
                                    ("assets/link.svg", b"/etc/passwd", stat.S_IFLNK | 0o777)], "symlink"),
            ("stray.irisplugin", [("plugin.json", manifest, regular), ("notes.txt", b"x", regular)], "notes.txt"),
            ("empty.irisplugin", [("assets/a.txt", b"x", regular)], "plugin.json"),
        ]:
            with self.subTest(archive=name):
                code, _, err = self._run_cli("check", str(make(name, entries)))
                self.assertNotEqual(code, 0)
                self.assertIn(needle, err)

    def test_preview_dry_run_isolates_profile_from_daily_environment(self):
        daily = self.root / "daily"
        (daily / "plugins-v2").mkdir(parents=True)
        (daily / "settings.conf").write_text("plugin_developer_mode = false\ntheme_id = graphite\n", encoding="utf-8")
        (daily / "plugins-v2/installed.json").write_text("{}", encoding="utf-8")
        (daily / "vault.json").write_text("{\"secret\": \"daily\"}", encoding="utf-8")
        before = {p: p.read_bytes() for p in daily.rglob("*") if p.is_file()}
        daily_env = {
            "IRIS_SETTINGS": str(daily / "settings.conf"),
            "IRIS_PLUGINS_V2": str(daily / "plugins-v2"),
            "IRIS_TEST_VAULT": str(daily / "vault.json"),
            "IRIS_CONTROL": str(daily / "ctl.sock"),
            "IRIS_BIN": str(self.root / "missing-iris"),
        }
        profile = self.root / "preview-profile"
        with patch.dict(os.environ, daily_env):
            code, out, err = self._run_cli("preview", str(EXAMPLES / "amber-dial"), "--dry-run",
                                           "--profile-dir", str(profile))
            self.assertEqual(code, 0, err)
            for key, value in daily_env.items():
                self.assertEqual(os.environ[key], value, "daily environment must stay untouched")
        plan = json.loads(out)
        self.assertFalse(plan["launched"])
        self.assertTrue(plan["offline"])
        self.assertEqual(plan["validation"], iris_plugin.VERIFIED)
        resolved = profile.resolve()
        self.assertEqual(set(plan["env"]), {"IRIS_SETTINGS", "IRIS_PLUGINS_V2", "IRIS_TEST_VAULT", "IRIS_CONTROL"})
        for key, value in plan["env"].items():
            self.assertNotEqual(value, daily_env.get(key))
            if os.name != "nt" or key != "IRIS_CONTROL":
                self.assertTrue(Path(value).is_relative_to(resolved), f"{key}={value} escapes the profile")
        settings = (profile / "settings.conf").read_text(encoding="utf-8")
        self.assertIn("plugin_developer_mode = true", settings)
        self.assertIn("auto_update = off", settings)
        dev = Path(plan["dev_dir"])
        self.assertTrue((dev / "plugin.json").is_file() and (dev / "assets/player.json").is_file())
        self.assertEqual(plan["control_command"], f"plugin_dev_open {dev}")
        self.assertEqual(before, {p: p.read_bytes() for p in daily.rglob("*") if p.is_file()})

        env = iris_plugin.preview_environment(resolved, base_env={"PATH": "/bin", "IRIS_FUTURE": "x",
                                                                  "iris_lower": "y"})
        self.assertEqual(env["PATH"], "/bin")
        self.assertNotIn("IRIS_FUTURE", env)
        self.assertNotIn("iris_lower", env)

        # A real (unmarked, non-empty) directory is never adopted as a preview profile.
        code, _, err = self._run_cli("preview", str(EXAMPLES / "amber-dial"), "--dry-run",
                                     "--profile-dir", str(daily))
        self.assertNotEqual(code, 0)
        self.assertIn("refusing", err)
        self.assertEqual(before, {p: p.read_bytes() for p in daily.rglob("*") if p.is_file()})
        # A previous preview profile (marked) is recycled.
        code, _, err = self._run_cli("preview", str(EXAMPLES / "amber-dial"), "--dry-run",
                                     "--profile-dir", str(profile), "--online")
        self.assertEqual(code, 0, err)
        self.assertNotIn("auto_update", (profile / "settings.conf").read_text(encoding="utf-8"))

    def test_build_example_plugins_packs_assets_deterministically(self):
        parts = build_examples.collect_assets(EXAMPLES / "amber-dial")
        self.assertEqual(sorted(parts), sorted([
            "assets/disc-grooves.svg", "assets/lyrics.json", "assets/locales/en.json",
            "assets/locales/ja.json", "assets/locales/zh-Hans.json", "assets/play.svg", "assets/player.json",
        ]))
        parts["plugin.json"] = b"{}\n"
        a, b = self.root / "a.irisplugin", self.root / "b.irisplugin"
        build_examples.write_archive(a, parts)
        build_examples.write_archive(b, dict(reversed(list(parts.items()))))
        self.assertEqual(a.read_bytes(), b.read_bytes())
        with zipfile.ZipFile(a) as zf:
            self.assertEqual(zf.namelist(), sorted(parts))
            for info in zf.infolist():
                self.assertEqual(info.compress_type, zipfile.ZIP_STORED)
                self.assertEqual(info.date_time, (1980, 1, 1, 0, 0, 0))
                self.assertEqual(info.external_attr, 0o100644 << 16)
        self.assertEqual(build_examples.collect_assets(EXAMPLES / "cinema-ui"), {})

    def _create_symlink_or_skip(self, target: Path, link: Path):
        try:
            os.symlink(target, link)
        except OSError as exc:
            if os.name == "nt" and getattr(exc, "winerror", None) == 1314:
                self.skipTest("Windows requires symlink privilege (winerror 1314)")
            raise

    @unittest.skipUnless(hasattr(os, "symlink"), "platform does not support symlinks")
    def test_build_example_plugins_collect_assets_rejects_symlinks_and_propagates_io_errors(self):
        pkg = _copy_package(EXAMPLES / "amber-dial", self.root / "linked")
        self.assertTrue((pkg / "assets").is_dir())
        link = pkg / "assets/link.json"
        self.assertFalse(link.exists())
        self._create_symlink_or_skip(pkg / "plugin.json", link)
        with self.assertRaisesRegex(ValueError, "symlink"):
            build_examples.collect_assets(pkg)
        # Non-privilege OSErrors (such as a missing directory) must not be swallowed.
        with self.assertRaises(FileNotFoundError):
            self._create_symlink_or_skip(pkg / "plugin.json", pkg / "missing-dir/link.json")

    def test_check_thread_spawns_rejects_std_thread_scope(self):
        rel = Path("crates/iris-core/src/example.rs")
        for snippet in (
            "pub fn f() { std::thread::scope(|_| {}); }\n",
            "use std::thread::scope;\npub fn f() {}\n",
            "use std::thread::{self, scope};\npub fn f() {}\n",
        ):
            with self.assertRaisesRegex(AssertionError, "unregistered OS thread"):
                check_project.check_thread_spawns(rel, snippet)

    def test_validator_parity_limits_extended_manifest_svg_and_cross_view_regions(self):
        # 6.1: View & Locale JSON must be capped at 64 KiB (MESSAGE_LIMIT), matching Host.
        view_pkg = _copy_package(EXAMPLES / "amber-dial", self.root / "big-view")
        big_padding = " " * (iris_plugin.MESSAGE_LIMIT + 16)
        (view_pkg / "assets/player.json").write_text(
            big_padding + (view_pkg / "assets/player.json").read_text(encoding="utf-8"),
            encoding="utf-8",
        )
        res = _canonical(view_pkg)
        self.assertEqual(res.status, iris_plugin.REJECTED)
        self.assertTrue(
            any(d["file"] == "assets/player.json" and d["code"] == "too_large"
                for d in res.report["diagnostics"]),
            res.report,
        )

        locale_pkg = _copy_package(EXAMPLES / "amber-dial", self.root / "big-locale")
        (locale_pkg / "assets/locales/en.json").write_text(
            big_padding + (locale_pkg / "assets/locales/en.json").read_text(encoding="utf-8"),
            encoding="utf-8",
        )
        res = _canonical(locale_pkg)
        self.assertEqual(res.status, iris_plugin.REJECTED)
        self.assertTrue(
            any(d["file"] == "assets/locales/en.json" and d["code"] == "too_large"
                for d in res.report["diagnostics"]),
            res.report,
        )

        # 6.2: Extended manifest checks (theme, preset, network, url_patterns, text/bidi controls).
        extended_cases = [
            ("bad theme hex color", "cinema-ui", "theme",
             lambda m: m["theme"].update(accent="not-hex")),
            ("bad theme inline svg", "cinema-ui", "theme",
             lambda m: m["theme"].update(icons={"play": '<svg width="2048" height="2048"><path d="M0 0"/></svg>'})),
            ("bad preset speed", "cinema-ui", "preset",
             lambda m: m.update(preset={"name": "Bad", "playback": {"speed": 100.0}})),
            ("bad preset sub_pos", "cinema-ui", "preset",
             lambda m: m.update(preset={"name": "Bad", "playback": {"sub_pos": 200}})),
            ("bad network port 0", "cinema-ui", "network",
             lambda m: m.update(network={"net_hosts": [{"host": "example.com", "schemes": ["https"], "ports": [0]}]})),
            ("bad network tcp wildcard", "cinema-ui", "network",
             lambda m: m.update(network={"tcp_targets": [{"host": "*.example.com", "schemes": ["tls"], "ports": [443]}]})),
            ("bad url pattern", "cinema-ui", "url_patterns",
             lambda m: m.update(url_patterns=["https://*.com/*"])),
            ("bidi control in author", "cinema-ui", "author",
             lambda m: m.update(author="Evil\u202eAuthor")),
        ]
        for label, base, expected_field, mutate in extended_cases:
            with self.subTest(case=label):
                pkg = _copy_package(EXAMPLES / base, self.root / re.sub(r"\W+", "-", label))
                _edit_json(pkg / "plugin.json", mutate)
                res = _canonical(pkg)
                self.assertEqual(res.status, iris_plugin.REJECTED, label)
                self.assertTrue(
                    any(d["file"] == "plugin.json" and d["field"] == expected_field
                        for d in res.report["diagnostics"]),
                    f"{label}: expected field {expected_field!r} in {res.report['diagnostics']}",
                )

        # 6.3: Canonical SVG safety parity (2048px, %, nested <svg>, 100:1 viewBox, closing-tag attrs,
        # and positive parity on exact 16,384B SVG + trailing newline).
        svg_bad_cases = [
            ("2048px svg", '<svg width="2048" height="2048"><rect x="0" y="0" width="10" height="10"/></svg>'),
            ("percent units svg", '<svg width="100%" height="100%"><rect x="0" y="0" width="10" height="10"/></svg>'),
            ("nested svg", '<svg viewBox="0 0 24 24"><svg viewBox="0 0 12 12"><path d="M0 0"/></svg></svg>'),
            ("100:1 viewBox", '<svg viewBox="0 0 100 1"><path d="M0 0"/></svg>'),
            ("case-mismatched viewbox", '<svg viewbox="0 0 24 24"><path d="M0 0"/></svg>'),
            ("closing tag attrs", '<svg viewBox="0 0 24 24"><path d="M0 0"></path x="1"></svg>'),
        ]
        for label, svg_body in svg_bad_cases:
            with self.subTest(svg_case=label):
                pkg = _copy_package(EXAMPLES / "amber-dial", self.root / ("svg-" + re.sub(r"\W+", "-", label)))
                (pkg / "assets/play.svg").write_text(svg_body, encoding="utf-8")
                res = _canonical(pkg)
                self.assertEqual(res.status, iris_plugin.REJECTED, label)
                self.assertTrue(
                    any(d["file"] == "assets/play.svg" and d["code"] == "unsafe_svg"
                        for d in res.report["diagnostics"]),
                    f"{label}: {res.report['diagnostics']}",
                )

        exact_svg_pkg = _copy_package(EXAMPLES / "amber-dial", self.root / "svg-exact-16k-nl")
        prefix = '<svg viewBox="0 0 24 24"><path d="'
        suffix = '"/></svg>'
        exact_16k_plus_nl = prefix + ("M" * (16384 - len(prefix) - len(suffix))) + suffix + "\n"
        self.assertEqual(len(exact_16k_plus_nl), 16385)
        (exact_svg_pkg / "assets/play.svg").write_text(exact_16k_plus_nl, encoding="utf-8")
        res = _canonical(exact_svg_pkg)
        self.assertEqual(res.status, iris_plugin.VERIFIED, res.report)

        # 6.5: Cross-view duplicate_region_id rejected by canonical validator & pack.
        dup_region_pkg = _copy_package(EXAMPLES / "amber-dial", self.root / "dup-region")
        _edit_json(
            dup_region_pkg / "assets/lyrics.json",
            lambda doc: doc["children"].append({"kind": "region", "id": "marks", "fallback": []}),
        )
        res = _canonical(dup_region_pkg)
        self.assertEqual(res.status, iris_plugin.REJECTED)
        self.assertTrue(
            any(d["code"] == "duplicate_region_id" and d["file"] == "assets/lyrics.json"
                for d in res.report["diagnostics"]),
            res.report,
        )
        code, _, err = self._run_cli("pack", str(dup_region_pkg))
        self.assertNotEqual(code, 0)
        self.assertIn("duplicate region id", err)

    @unittest.skipIf(os.name == "nt", "shebang-based fake executables")
    def test_preview_does_not_hijack_iris_bin_as_validator(self):
        # 6.4: preview --iris-bin is the GUI executable to launch, NEVER invoked as validator.
        fake_gui = self.root / "fake-iris-gui"
        fake_gui.write_text(
            f"#!{sys.executable}\n"
            "import sys\n"
            "sys.stderr.write('GUI binary must NOT be invoked as validator\\n')\n"
            "sys.exit(99)\n",
            encoding="utf-8",
        )
        fake_gui.chmod(0o755)

        profile = self.root / "preview-no-hijack"
        code, out, err = self._run_cli(
            "preview", str(EXAMPLES / "amber-dial"), "--dry-run",
            "--profile-dir", str(profile), "--iris-bin", str(fake_gui),
        )
        self.assertEqual(code, 0, msg=f"preview failed when --iris-bin passed: {err}")
        plan = json.loads(out)
        self.assertEqual(plan["validation"], iris_plugin.VERIFIED)
        self.assertEqual(plan["command"], [str(fake_gui)])
        self.assertFalse(plan["launched"])

        # Explicit --validator on preview still overrides the checkout validator.
        fake_val = self.root / "fake-preview-validator"
        fake_val.write_text(
            f"#!{sys.executable}\n"
            "import json, sys\n"
            "assert sys.argv[1] == '--dir'\n"
            "print(json.dumps({'ok': True, 'api_version': '0.1.0', 'derived_scope': None}))\n",
            encoding="utf-8",
        )
        fake_val.chmod(0o755)
        profile2 = self.root / "preview-explicit-val"
        code, out, err = self._run_cli(
            "preview", str(EXAMPLES / "amber-dial"), "--dry-run",
            "--profile-dir", str(profile2),
            "--iris-bin", str(fake_gui),
            "--validator", str(fake_val),
        )
        self.assertEqual(code, 0, err)
        plan2 = json.loads(out)
        self.assertEqual(plan2["validation"], iris_plugin.VERIFIED)
        self.assertEqual(plan2["command"], [str(fake_gui)])

    def test_parity_package_paths_entry_budget_zip_dirs_fifo_and_reserved_id(self):
        # 6.7a: Standalone validate-manifest rejects reserved iris.* ID unless --allow-official.
        reserved_pkg = _copy_package(EXAMPLES / "cinema-ui", self.root / "iris-fake")
        _edit_json(reserved_pkg / "plugin.json", lambda m: m.update(id="iris.fake"))
        res_denied = _canonical(reserved_pkg)
        self.assertEqual(res_denied.status, iris_plugin.REJECTED)
        self.assertTrue(
            any(d["code"] == "reserved_plugin_id" and d["field"] == "id"
                for d in res_denied.report["diagnostics"]),
            res_denied.report,
        )
        res_allowed = iris_plugin.run_canonical_validation(
            reserved_pkg, argparse.Namespace(allow_official=True)
        )
        self.assertEqual(res_allowed.status, iris_plugin.VERIFIED, res_allowed.report)

        # 6.7b: Standalone validate-manifest rejects invalid asset names (spaces, trailing dot, CON) & FIFOs.
        for label, rel_path in [
            ("space", "assets/bad name.txt"),
            ("trailing-dot", "assets/bad."),
            ("windows-reserved", "assets/CON.txt"),
        ]:
            with self.subTest(asset_path=label):
                # Win32 strips trailing dots and treats CON as a device. A ZIP
                # preserves the exact spelling on every platform.
                archive = self.root / f"bad-path-{label}.irisplugin"
                with zipfile.ZipFile(archive, "w") as zf:
                    zf.writestr("plugin.json", (EXAMPLES / "cinema-ui/plugin.json").read_bytes())
                    zf.writestr(rel_path, b"x")
                with self.assertRaisesRegex(ValueError, "invalid archive path"):
                    iris_plugin.extract_archive_safely(archive, self.root / f"bad-path-out-{label}")
                if os.name == "nt" and label in ("trailing-dot", "windows-reserved"):
                    continue
                pkg = _copy_package(EXAMPLES / "cinema-ui", self.root / f"bad-path-{label}")
                p = pkg / rel_path
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_bytes(b"x")
                res = _canonical(pkg)
                self.assertEqual(res.status, iris_plugin.REJECTED, label)
                self.assertTrue(
                    any(d["code"] == "invalid_asset_path" for d in res.report["diagnostics"]),
                    res.report,
                )

        if hasattr(os, "mkfifo"):
            fifo_pkg = _copy_package(EXAMPLES / "cinema-ui", self.root / "fifo-dev")
            (fifo_pkg / "assets").mkdir()
            os.mkfifo(fifo_pkg / "assets/pipe.dat")
            res = _canonical(fifo_pkg)
            self.assertEqual(res.status, iris_plugin.REJECTED)
            self.assertTrue(
                any(d["code"] == "asset_non_regular" for d in res.report["diagnostics"]),
                res.report,
            )

        # 6.7c: Dev-dir ENTRY_LIMIT counts plugin.json + assets/ dir + asset files (1024 exact).
        budget_pkg = _copy_package(EXAMPLES / "cinema-ui", self.root / "entry-budget")
        assets = budget_pkg / "assets"
        assets.mkdir()
        # plugin.json (1) + assets/ (1) + 1022 files = 1024 -> accepted
        for i in range(1022):
            (assets / f"f{i:04d}.txt").write_bytes(b"a")
        _, parts = iris_plugin.collect_package_parts(budget_pkg, release=True, no_build=True)
        self.assertEqual(len(parts), 1023)
        self.assertEqual(_canonical(budget_pkg).status, iris_plugin.VERIFIED)
        # Adding one more file makes 1025 > ENTRY_LIMIT -> rejected by BOTH iris-plugin.py and validate-manifest!
        (assets / "f1022.txt").write_bytes(b"a")
        with self.assertRaisesRegex(ValueError, "ENTRY_LIMIT"):
            iris_plugin.collect_package_parts(budget_pkg, release=True, no_build=True)
        res_over = _canonical(budget_pkg)
        self.assertEqual(res_over.status, iris_plugin.REJECTED)
        self.assertTrue(
            any(d["code"] == "entry_limit" for d in res_over.report["diagnostics"]),
            res_over.report,
        )

        # 6.7d: extract_archive_safely checks ZIP dir collisions, non-zero dir size, and FIFO/socket modes
        # BEFORE skipping info.is_dir().
        manifest = (EXAMPLES / "cinema-ui/plugin.json").read_bytes()
        regular = stat.S_IFREG | 0o644
        directory = stat.S_IFDIR | 0o755
        fifo = stat.S_IFIFO | 0o644

        def make_zip(name, entries):
            path = self.root / name
            with zipfile.ZipFile(path, "w") as zf:
                for entry_name, data, mode in entries:
                    info = zipfile.ZipInfo(entry_name, (1980, 1, 1, 0, 0, 0))
                    info.external_attr = mode << 16
                    zf.writestr(info, data)
            return path

        bad_archives = [
            ("dir-case-collision.irisplugin",
             [("plugin.json", manifest, regular),
              ("assets/sub/", b"", directory),
              ("assets/SUB/", b"", directory)],
             "duplicate"),
            ("dir-file-case-collision.irisplugin",
             [("plugin.json", manifest, regular),
              ("assets/sub/", b"", directory),
              ("assets/SUB", b"x", regular)],
             "duplicate"),
            ("dir-nonzero-size.irisplugin",
             [("plugin.json", manifest, regular),
              ("assets/sub/", b"payload", directory)],
             "zero size"),
            ("fifo-entry.irisplugin",
             [("plugin.json", manifest, regular),
              ("assets/pipe.dat", b"", fifo)],
             "unix file mode"),
            ("fifo-dir-entry.irisplugin",
             [("plugin.json", manifest, regular),
              ("assets/pipe/", b"", fifo)],
             "unix file mode"),
            ("dir-mode-on-file.irisplugin",
             [("plugin.json", manifest, regular),
              ("assets/fakefile", b"", directory)],
             "directory unix mode"),
        ]
        for archive_name, entries, needle in bad_archives:
            with self.subTest(archive=archive_name):
                arc = make_zip(archive_name, entries)
                with self.assertRaisesRegex(ValueError, needle):
                    iris_plugin.extract_archive_safely(arc, self.root / ("out-" + archive_name))

    def test_api_0_1_5_font_and_rtl_manifest_validation_and_floor(self):
        real_ttf = (REPO / "Resources/Fonts/IBMPlexMono-Regular.ttf").read_bytes()
        pkg = self.root / "rtl-font-theme"
        (pkg / "assets").mkdir(parents=True)
        (pkg / "assets/mono.ttf").write_bytes(real_ttf)
        manifest = {
            "id": "vendor.rtl-font",
            "name": "RTL Font Theme",
            "version": "1.0.0",
            "api_version": "0.1.5",
            "protocol": 2,
            "abi": 2,
            "entry": None,
            "permissions": ["ui_theme"],
            "theme": {
                "name": "RTL Font",
                "direction": "rtl",
                "fonts": {"mono": "assets/mono.ttf"},
            },
        }
        (pkg / "plugin.json").write_text(json.dumps(manifest), encoding="utf-8")
        iris_plugin.validate_manifest(manifest)
        self.assertEqual(_canonical(pkg).status, iris_plugin.VERIFIED)

        # Older API version (0.1.4) using theme.fonts or theme.direction is rejected.
        old_api = json.loads(json.dumps(manifest))
        old_api["api_version"] = "0.1.4"
        with self.assertRaisesRegex(ValueError, "0.1.5"):
            iris_plugin.validate_manifest(old_api)

        # Reserved scoped prefix `irf-` in ui_font/mono_font is rejected.
        spoof = json.loads(json.dumps(manifest))
        spoof["theme"]["ui_font"] = "irf-u-0123456789abcdef012345"
        with self.assertRaisesRegex(ValueError, "irf-"):
            iris_plugin.validate_manifest(spoof)

        # Invalid font slot or non-ttf/otf path is rejected.
        bad_slot = json.loads(json.dumps(manifest))
        bad_slot["theme"]["fonts"] = {"display": "assets/mono.ttf"}
        with self.assertRaisesRegex(ValueError, "ui.*mono"):
            iris_plugin.validate_manifest(bad_slot)

        bad_ext = json.loads(json.dumps(manifest))
        bad_ext["theme"]["fonts"] = {"mono": "assets/mono.woff2"}
        with self.assertRaisesRegex(ValueError, r"\.ttf.*\.otf"):
            iris_plugin.validate_manifest(bad_ext)

        # Corrupt font bytes fail canonical validator cleanly.
        (pkg / "assets/mono.ttf").write_bytes(b"ttcf\x00\x01\x00\x00not-a-single-font")
        res = _canonical(pkg)
        self.assertEqual(res.status, iris_plugin.REJECTED)
        self.assertTrue(
            any(d["code"] == "invalid_font_asset" for d in res.report["diagnostics"]),
            res.report,
        )

    def test_watch_snapshot_debouncer_cycles_error_recovery_and_preview_watch(self):
        proj = self.root / "watch-theme"
        code, _, err = self._run_cli(
            "init", str(proj), "--id", "vendor.watch-demo", "--name", "Watch Demo", "--template", "theme"
        )
        self.assertEqual(code, 0, err)
        (proj / "assets").mkdir()
        (proj / "assets/note.txt").write_text("v1\n", encoding="utf-8")
        # Ignored artifacts under dist/, target/, .git/, and editor swap files must not affect snapshots.
        (proj / "dist").mkdir()
        (proj / "dist/ignored.irisplugin").write_bytes(b"zip")
        (proj / "assets/.#swap.txt").write_text("swap", encoding="utf-8")
        (proj / "assets/temp.swp").write_text("swap", encoding="utf-8")

        snap1 = iris_plugin.snapshot_plugin_tree(proj)
        self.assertIn("plugin.json", snap1)
        self.assertIn("assets/note.txt", snap1)
        self.assertNotIn("dist/ignored.irisplugin", snap1)
        self.assertNotIn("assets/.#swap.txt", snap1)
        self.assertNotIn("assets/temp.swp", snap1)
        # Remove simulated editor swap files before running strict package collection.
        (proj / "assets/.#swap.txt").unlink()
        (proj / "assets/temp.swp").unlink()

        # Debouncer coalesces rapid mutations and fires only after quiet period.
        deb = iris_plugin.WatchDebouncer(snap1, debounce_s=0.3)
        self.assertFalse(deb.observe(snap1, 1.0))
        snap2 = {**snap1, "assets/note.txt": (snap1["assets/note.txt"][0] + 1, 5)}
        self.assertFalse(deb.observe(snap2, 1.1))
        snap3 = {**snap2, "assets/note.txt": (snap2["assets/note.txt"][0] + 1, 7)}
        self.assertFalse(deb.observe(snap3, 1.25))  # resets quiet timer
        self.assertFalse(deb.observe(snap3, 1.45))  # only 0.20s quiet so far
        self.assertTrue(deb.observe(snap3, 1.56))   # >= 0.30s quiet -> fire once
        self.assertFalse(deb.observe(snap3, 2.0))   # stays idle until next change

        # `watch --once` runs canonical check + pack + live plugin_reload over IRIS_CONTROL.
        sent_commands: list[tuple[str, str]] = []

        def fake_send(command: str, endpoint: str, timeout: float) -> str:
            sent_commands.append((command, endpoint))
            return command

        dev_dir = self.root / "watch-dev-stage"
        out_dir = self.root / "watch-dist"
        with patch.object(iris_plugin, "_send_control_command", side_effect=fake_send):
            code, stdout, stderr = self._run_cli(
                "watch",
                str(proj),
                "--out",
                str(out_dir),
                "--dev-dir",
                str(dev_dir),
                "--control",
                "mock://control",
                "--once",
                "--require-verified",
            )
        self.assertEqual(code, 0, stderr)
        rec = json.loads(stdout.strip())
        self.assertTrue(rec["ok"])
        self.assertEqual(rec["id"], "vendor.watch-demo")
        self.assertEqual(rec["validation"], iris_plugin.VERIFIED)
        self.assertTrue(rec["reloaded"])
        self.assertEqual(len(sent_commands), 1)
        self.assertEqual(sent_commands[0][1], "mock://control")
        self.assertEqual(
            sent_commands[0][0],
            f"plugin_reload vendor.watch-demo {dev_dir.resolve()}",
        )
        self.assertTrue((out_dir / "vendor.watch-demo-v0.0.1.irisplugin").is_file())
        self.assertTrue((dev_dir / "assets/note.txt").is_file())

        # Watch loop recovers cleanly from a transient invalid edit and reloads on the next valid edit.
        sent_commands.clear()
        orig_manifest = (proj / "plugin.json").read_text(encoding="utf-8")
        tick = {"t": 0.0, "step": 0}

        def fake_sleep(dt: float) -> None:
            tick["t"] += dt
            tick["step"] += 1
            if tick["step"] == 1:
                # Introduce broken JSON edit
                (proj / "plugin.json").write_text("{broken json", encoding="utf-8")
            elif tick["step"] == 3:
                # Fix manifest and bump version to 0.1.1
                fixed = json.loads(orig_manifest)
                fixed["version"] = "0.1.1"
                (proj / "plugin.json").write_text(json.dumps(fixed), encoding="utf-8")

        watch_ns = argparse.Namespace(
            dir=proj,
            plugin_id=None,
            out=out_dir,
            dev_dir=dev_dir,
            debug=False,
            no_build=True,
            no_reload=False,
            control="mock://control",
            timeout=5.0,
            interval=0.2,
            debounce=0.1,
            once=False,
            skip_initial=True,
            validator=None,
            iris_bin=None,
            no_verify=False,
            require_verified=True,
        )
        with (
            patch.object(iris_plugin, "_send_control_command", side_effect=fake_send),
            contextlib.redirect_stdout(io.StringIO()),
            contextlib.redirect_stderr(io.StringIO()),
        ):
            events = iris_plugin._watch_loop(
                proj,
                watch_ns,
                control_endpoint="mock://control",
                max_cycles=2,
                sleep_fn=fake_sleep,
                clock_fn=lambda: tick["t"],
            )
        self.assertEqual(len(events), 2)
        self.assertFalse(events[0]["ok"])
        self.assertTrue(events[1]["ok"])
        self.assertEqual(events[1]["version"], "0.1.1")
        self.assertEqual(len(sent_commands), 1)

        # `preview --watch --dry-run` records watch: true cleanly.
        code, stdout, stderr = self._run_cli(
            "preview", str(proj), "--watch", "--dry-run", "--require-verified"
        )
        self.assertEqual(code, 0, stderr)
        plan = json.loads(stdout)
        self.assertTrue(plan["watch"])
        self.assertEqual(plan["validation"], iris_plugin.VERIFIED)

    def test_validate_manifest_handles_skip_serializing_if_svg_too_large_and_script_entries(self):
        # IR-072: Explicit skip_serializing_if empty/null fields accepted by host decode_exact
        # must also be accepted by validate-manifest (not misreported as unknown_key).
        exact_pkg = self.root / "skip-ser-exact"
        exact_pkg.mkdir()
        (exact_pkg / "plugin.wasm").write_bytes(DUMMY_WASM)
        manifest = {
            "id": "vendor.skip-exact",
            "name": "Skip Exact",
            "version": "0.0.1",
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "permissions": ["ui_dock_panel"],
            "subscribe_events": ["dock_panel"],
            "dock_panels": [{"id": "notes", "title": "Notes", "speech": None}],
            "dependencies": [],
            "delivery_contracts": [],
            "viewport_gestures": {},
        }
        (exact_pkg / "plugin.json").write_text(json.dumps(manifest), encoding="utf-8")
        res = _canonical(exact_pkg)
        self.assertEqual(res.status, iris_plugin.VERIFIED, res.report)

        # Control: genuinely unknown key on manifest still rejected.
        bad_exact = self.root / "skip-ser-unknown"
        bad_exact.mkdir()
        (bad_exact / "plugin.wasm").write_bytes(DUMMY_WASM)
        (bad_exact / "plugin.json").write_text(
            json.dumps(manifest | {"bogus_key": 1}), encoding="utf-8"
        )
        res_bad = _canonical(bad_exact)
        self.assertEqual(res_bad.status, iris_plugin.REJECTED)

        # IR-075: Oversized SVG (>16 KiB trimmed or >17 KiB raw) must emit `too_large`, not `unsafe_svg`.
        prefix = '<svg viewBox="0 0 24 24"><path d="'
        suffix = '"/></svg>'
        for label, extra in [("16385-trimmed", 1), ("20kib-raw", 4096)]:
            with self.subTest(svg_oversize=label):
                pkg = _copy_package(EXAMPLES / "amber-dial", self.root / f"svg-over-{label}")
                fill = 16384 - len(prefix) - len(suffix) + extra
                (pkg / "assets/play.svg").write_text(
                    prefix + ("M" * fill) + suffix, encoding="utf-8"
                )
                res_svg = _canonical(pkg)
                self.assertEqual(res_svg.status, iris_plugin.REJECTED)
                self.assertTrue(
                    any(
                        d["file"] == "assets/play.svg" and d["code"] == "too_large"
                        for d in res_svg.report["diagnostics"]
                    ),
                    f"{label}: {res_svg.report['diagnostics']}",
                )
                self.assertFalse(
                    any(
                        d["file"] == "assets/play.svg" and d["code"] == "unsafe_svg"
                        for d in res_svg.report["diagnostics"]
                    ),
                    f"{label}: {res_svg.report['diagnostics']}",
                )

        # IR-073 validator entry checks: plugin.js must not be validated as Wasm magic,
        # stray plugin.js/plugin.wasm pairs are rejected, and non-UTF-8/oversized plugin.js fails cleanly.
        script_pkg = self.root / "script-entry-ok"
        script_pkg.mkdir()
        script_manifest = {
            "id": "vendor.script-demo",
            "name": "Script Demo",
            "version": "0.0.1",
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.js",
            "permissions": [],
        }
        (script_pkg / "plugin.json").write_text(json.dumps(script_manifest), encoding="utf-8")
        (script_pkg / "plugin.js").write_text("export function run() {}\n", encoding="utf-8")
        res_script = _canonical(script_pkg)
        # Never report wasm_magic / missing_entry / invalid_script for valid plugin.js.
        self.assertFalse(
            any(
                d["code"] in ("wasm_magic", "missing_entry", "invalid_script", "too_large")
                for d in res_script.report.get("diagnostics", [])
            ),
            res_script.report,
        )

        # Bad plugin.js cases: binary Wasm header, non-UTF-8, stray plugin.wasm alongside plugin.js,
        # stray plugin.js in declarative package.
        wasm_in_js = self.root / "script-wasm-bytes"
        wasm_in_js.mkdir()
        (wasm_in_js / "plugin.json").write_text(json.dumps(script_manifest), encoding="utf-8")
        (wasm_in_js / "plugin.js").write_bytes(DUMMY_WASM)
        res_wasm_js = _canonical(wasm_in_js)
        self.assertTrue(
            any(d["file"] == "plugin.js" and d["code"] == "invalid_script"
                for d in res_wasm_js.report["diagnostics"]),
            res_wasm_js.report,
        )

        both_entries = self.root / "script-stray-wasm"
        both_entries.mkdir()
        (both_entries / "plugin.json").write_text(json.dumps(script_manifest), encoding="utf-8")
        (both_entries / "plugin.js").write_text("export function run() {}\n", encoding="utf-8")
        (both_entries / "plugin.wasm").write_bytes(DUMMY_WASM)
        res_both = _canonical(both_entries)
        self.assertTrue(
            any(d["file"] == "plugin.wasm" and d["code"] == "stray_wasm"
                for d in res_both.report["diagnostics"]),
            res_both.report,
        )

        decl_stray_js = _copy_package(EXAMPLES / "cinema-ui", self.root / "decl-stray-js")
        (decl_stray_js / "plugin.js").write_text("export function run() {}\n", encoding="utf-8")
        res_decl_js = _canonical(decl_stray_js)
        self.assertEqual(res_decl_js.status, iris_plugin.REJECTED)
        self.assertTrue(
            any(d["file"] == "plugin.js" and d["code"] == "stray_script"
                for d in res_decl_js.report["diagnostics"]),
            res_decl_js.report,
        )

        # IR-071 Python parity: single-line helper rejects U+2028 and U+2029.
        self.assertTrue(iris_plugin._has_disallowed_single_line_char("a\u2028b"))
        self.assertTrue(iris_plugin._has_disallowed_single_line_char("a\u2029b"))
        self.assertFalse(iris_plugin._has_disallowed_single_line_char("Clean Title 标题"))

    def test_cmd_preview_cleans_up_child_process_and_temp_profile_on_errors_and_interrupt(self):
        # IR-112: cmd_preview must terminate/wait/kill child process and delete temp profile
        # on timeout, KeyboardInterrupt, watch error, or missing binary, while preserving
        # explicit --profile-dir, --keep-profile, and --dry-run.
        proj = _copy_package(EXAMPLES / "cinema-ui", self.root / "preview-cleanup-pkg")
        fake_bin = self.root / "fake-iris"
        fake_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")

        class FakeProc:
            def __init__(self, *, ignore_terminate=False, wait_exc=None, exit_code=0):
                self.ignore_terminate = ignore_terminate
                self.wait_exc = wait_exc
                self.exit_code = exit_code
                self.alive = True
                self.terminated = 0
                self.killed = 0
                self.waited = 0

            def poll(self):
                return None if self.alive else self.exit_code

            def terminate(self):
                self.terminated += 1
                if not self.ignore_terminate:
                    self.alive = False

            def kill(self):
                self.killed += 1
                self.alive = False

            def wait(self, timeout=None):
                self.waited += 1
                if self.wait_exc is not None:
                    exc = self.wait_exc
                    self.wait_exc = None
                    raise exc
                if self.alive:
                    raise subprocess.TimeoutExpired(cmd="fake-iris", timeout=timeout or 0)
                return self.exit_code

        def make_args(**overrides):
            base = dict(
                dir=str(proj),
                debug=False,
                no_build=True,
                profile_dir=None,
                keep_profile=False,
                online=False,
                iris_bin=str(fake_bin),
                dry_run=False,
                timeout=0.0,
                watch=False,
                interval=0.1,
                debounce=0.1,
                validator=None,
                no_verify=True,
                require_verified=False,
            )
            base.update(overrides)
            return argparse.Namespace(**base)

        # Case 1: Handshake timeout with unresponsive child -> terminate -> wait timeout -> kill -> wait,
        # and auto-created temp profile is deleted.
        created_profiles: list[Path] = []
        orig_prepare = iris_plugin._prepare_preview_profile

        def track_prepare(requested):
            p = orig_prepare(requested)
            created_profiles.append(p)
            return p

        proc1 = FakeProc(ignore_terminate=True)
        with (
            patch.object(iris_plugin, "_prepare_preview_profile", side_effect=track_prepare),
            patch.object(iris_plugin.subprocess, "Popen", return_value=proc1),
            patch.object(iris_plugin, "_send_control_command", side_effect=OSError("refused")),
        ):
            with self.assertRaisesRegex(RuntimeError, "did not accept"):
                iris_plugin.cmd_preview(make_args(timeout=-1.0))
        self.assertEqual(proc1.terminated, 1)
        self.assertEqual(proc1.killed, 1)
        self.assertGreaterEqual(proc1.waited, 2)
        self.assertFalse(proc1.alive)
        self.assertEqual(len(created_profiles), 1)
        self.assertFalse(created_profiles[0].exists(), "temp profile leaked on handshake timeout")

        # Case 2: KeyboardInterrupt during proc.wait() -> terminates child and deletes temp profile.
        created_profiles.clear()
        proc2 = FakeProc(wait_exc=KeyboardInterrupt())
        with (
            patch.object(iris_plugin, "_prepare_preview_profile", side_effect=track_prepare),
            patch.object(iris_plugin.subprocess, "Popen", return_value=proc2),
            patch.object(iris_plugin, "_send_control_command", return_value="ok"),
        ):
            with self.assertRaises(KeyboardInterrupt):
                iris_plugin.cmd_preview(make_args())
        self.assertEqual(proc2.terminated, 1)
        self.assertFalse(proc2.alive)
        self.assertFalse(created_profiles[0].exists(), "temp profile leaked on KeyboardInterrupt")

        # Case 3: Missing Iris binary deletes auto-created temp profile instead of leaking it.
        created_profiles.clear()
        with (
            patch.object(iris_plugin, "_prepare_preview_profile", side_effect=track_prepare),
            patch.object(iris_plugin, "_resolve_iris_bin", return_value=None),
        ):
            with self.assertRaises(FileNotFoundError):
                iris_plugin.cmd_preview(make_args(iris_bin=None))
        self.assertFalse(created_profiles[0].exists(), "temp profile leaked on FileNotFoundError")

        # Case 4 (controls): --keep-profile and explicit --profile-dir preserve profile on error,
        # while still terminating/reaping the child process.
        created_profiles.clear()
        proc4 = FakeProc()
        with (
            patch.object(iris_plugin, "_prepare_preview_profile", side_effect=track_prepare),
            patch.object(iris_plugin.subprocess, "Popen", return_value=proc4),
            patch.object(iris_plugin, "_send_control_command", side_effect=OSError("refused")),
        ):
            with self.assertRaises(RuntimeError):
                iris_plugin.cmd_preview(make_args(keep_profile=True, timeout=-1.0))
        self.assertEqual(proc4.terminated, 1)
        self.assertTrue(created_profiles[0].exists(), "--keep-profile should preserve temp profile")
        shutil.rmtree(created_profiles[0], ignore_errors=True)

        explicit_profile = self.root / "explicit-preview-profile"
        proc5 = FakeProc()
        with (
            patch.object(iris_plugin.subprocess, "Popen", return_value=proc5),
            patch.object(iris_plugin, "_send_control_command", side_effect=OSError("refused")),
        ):
            with self.assertRaises(RuntimeError):
                iris_plugin.cmd_preview(make_args(profile_dir=explicit_profile, timeout=-1.0))
        self.assertEqual(proc5.terminated, 1)
        self.assertTrue(explicit_profile.exists(), "explicit --profile-dir must not be deleted")

        # Case 5 (normal control): successful launch & clean exit cleans temp profile without terminating.
        created_profiles.clear()
        proc6 = FakeProc(exit_code=0)
        proc6.alive = False
        with (
            patch.object(iris_plugin, "_prepare_preview_profile", side_effect=track_prepare),
            patch.object(iris_plugin.subprocess, "Popen", return_value=proc6),
            patch.object(iris_plugin, "_send_control_command", return_value="ok"),
        ):
            plan = iris_plugin.cmd_preview(make_args())
        self.assertTrue(plan["launched"])
        self.assertEqual(plan["exit_code"], 0)
        self.assertEqual(proc6.terminated, 0)
        self.assertEqual(proc6.killed, 0)
        self.assertFalse(created_profiles[0].exists())


if __name__ == "__main__":
    unittest.main()
