#!/usr/bin/env python3
"""Unit and CLI tests for scripts/iris-plugin.py and devtools project gates."""
import contextlib
import hashlib
from importlib.util import module_from_spec, spec_from_file_location
import io
import json
import os
import re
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
                "1.2.3",
                "--author",
                "Test Author",
            )
            self.assertEqual(code, 0, msg=f"{template} init failed: {err}")
            self.assertIn(pid, out)

            manifest = json.loads((proj / "plugin.json").read_text(encoding="utf-8"))
            self.assertEqual(manifest["id"], pid)
            self.assertEqual(manifest["version"], "1.2.3")
            self.assertEqual(manifest["api_version"], iris_plugin.PLUGIN_API_VERSION)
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

            archive_name = f"{pid}-v1.2.3.irisplugin"
            bytes_a = (out_a / archive_name).read_bytes()
            bytes_b = (out_b / archive_name).read_bytes()
            self.assertEqual(bytes_a, bytes_b, "packed .irisplugin archives must be byte-for-byte deterministic")

            expected_sha = hashlib.sha256(bytes_a).hexdigest()
            sums = (out_a / "SHA256SUMS").read_text(encoding="utf-8")
            self.assertEqual(sums, f"{expected_sha}  {archive_name}\n")
            parsed = json.loads(stdout_a)
            self.assertEqual(parsed["sha256"], expected_sha)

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

    def test_manifest_fields_match_the_serialized_api_and_every_example(self):
        # Each of these deny_unknown_fields structs currently uses unrenamed public fields.
        api = SCRIPT_DIR.parent / "crates/iris-api/src"
        types = {
            "plugin": ("v2/manifest.rs", "Manifest"),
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
                                capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("api_version", result.stderr)
        self.assertFalse((project / "dist").exists())
        path.write_text(json.dumps(base), encoding="utf-8")
        subprocess.run([sys.executable, "-B", packer, "pack", ".", "--release"], cwd=project,
                       capture_output=True, check=True)
        self.assertTrue((project / "dist/SHA256SUMS").is_file())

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
        for notice in ("LICENSE-APACHE", "LICENSE-MIT"):
            self.assertTrue((guest.parent / notice).is_file())

    def test_check_devtools_gates_keeps_dev_sideload_a_runtime_setting(self):
        valid_pkgs = {
            "iris": {"features": {"devtools": ["iris-core/devtools", "iris-app/devtools"]}},
            "iris-core": {"features": {"devtools": []}},
            "iris-app": {"features": {"devtools": ["iris-core/devtools"]}},
            "iris-plugin-host": {"features": {"test-support": []}},
        }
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
                                    cwd=project, env={**os.environ, "PATH": ""}, capture_output=True, text=True)
            if mode == "light":
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertTrue((project / "dist/SHA256SUMS").is_file())
            else:
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("theme.mode", result.stderr)
                self.assertFalse((project / "dist").exists())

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
        with self.assertRaisesRegex(ValueError, "must define 'theme' or 'preset'"):
            iris_plugin.validate_manifest(empty_decl)

    def test_check_thread_spawns_rejects_std_thread_scope(self):
        rel = Path("crates/iris-core/src/example.rs")
        for snippet in (
            "pub fn f() { std::thread::scope(|_| {}); }\n",
            "use std::thread::scope;\npub fn f() {}\n",
            "use std::thread::{self, scope};\npub fn f() {}\n",
        ):
            with self.assertRaisesRegex(AssertionError, "unregistered OS thread"):
                check_project.check_thread_spawns(rel, snippet)


if __name__ == "__main__":
    unittest.main()
