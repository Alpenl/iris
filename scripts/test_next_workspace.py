"""Executable boundaries for M0-3a. Do not derive the oracle from Cargo.toml."""
from copy import deepcopy
from hashlib import sha256
from importlib.util import module_from_spec, spec_from_file_location
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


spec = spec_from_file_location("check_project", ROOT / "scripts/check-project.py")
checks = module_from_spec(spec)
spec.loader.exec_module(checks)


def cargo(root, *args):
    return subprocess.run(
        ["cargo", *args], cwd=root, capture_output=True, text=True, encoding="utf-8",
        env=dict(os.environ, CARGO_NET_OFFLINE="true", RUSTUP_AUTO_INSTALL="0"),
    )


class DependencyDiagnosticsTests(unittest.TestCase):
    """Exercise Cargo's resolved names independently of the current checkout's graph."""

    def setUp(self):
        self.core = ROOT / "crates/iris-core"
        self.packages = {
            "iris-core": dict(manifest_path=str(self.core / "Cargo.toml"), dependencies=[]),
            "iris-app": dict(manifest_path=str(ROOT / "crates/iris-app/Cargo.toml"),
                             dependencies=[dict(name="iris-core", path=str(self.core))]),
        }

    def test_direct_dependency_names_the_manifest_table_and_renamed_key(self):
        checks.check_workspace_edges(self.packages)
        edges = self.packages["iris-core"]["dependencies"]
        for package in ("gpui", "rusqlite"):
            with self.subTest(package=package):
                edges[:] = [dict(name=package, kind="build", rename="adapter", target="cfg(windows)", optional=True)]
                with self.assertRaisesRegex(AssertionError, "IRIS-ARCH-001") as error:
                    checks.check_workspace_edges(self.packages)
                message = str(error.exception)
                self.assertIn("crates/iris-core/Cargo.toml", message)
                self.assertIn("[target.'cfg(windows)'.build-dependencies] adapter", message)
                self.assertIn(f"adapter (package {package}) (optional)", message)
                self.assertIn("Remove", message)
                self.assertNotIn(str(ROOT), message)

    def test_missing_misdirected_and_forbidden_edges_have_distinct_remedies(self):
        edges = self.packages["iris-app"]["dependencies"]
        cases = (
            ([], "missing required production edges", "Restore", "[dependencies]"),
            ([dict(name="iris-core", kind="dev", rename="fixture")], "iris-core", "Restore",
             "[dev-dependencies] fixture"),
            ([dict(name="iris-core", path=str(ROOT / "private-copy"))], "from the workspace", 'path = "../iris-core"',
             "crates/iris-core"),
            (edges + [dict(name="iris-media")], "forbidden workspace", "Remove", "[dependencies] iris-media"),
            (edges + [dict(name="accesskit", rename="reader")], "forbidden backend or UI", "Remove",
             "[dependencies] reader"),
        )
        for dependencies, reason, remedy, location in cases:
            with self.subTest(reason=reason, location=location):
                self.packages["iris-app"]["dependencies"] = dependencies
                with self.assertRaisesRegex(AssertionError, "IRIS-ARCH-001") as error:
                    checks.check_workspace_edges(self.packages)
                message = str(error.exception)
                for part in ("crates/iris-app/Cargo.toml", reason, remedy, location):
                    self.assertIn(part, message)
                self.assertNotIn("private-copy", message)

    def test_direct_restrictions_keep_their_existing_kind_and_package_scope(self):
        for owner, normal in (("iris-api", ["serde"]), ("iris-mpv", [])):
            edges = [dict(name=name) for name in normal] + [dict(name="fixture", kind="dev")]
            pkg = dict(manifest_path=str(ROOT / "crates" / owner / "Cargo.toml"), dependencies=edges)
            checks.check_workspace_edges({owner: pkg})
            for name, kind in (("extra", None), ("bindgen", "build"), ("tokio", "dev")):
                with self.subTest(owner=owner, name=name):
                    bad = dict(pkg, dependencies=edges + [dict(name=name, kind=kind)])
                    with self.assertRaisesRegex(AssertionError, f"IRIS-ARCH-001.*{owner}.*{name}"):
                        checks.check_workspace_edges({owner: bad})

    def test_indirect_edge_locates_only_the_offending_branch_and_replays_offline(self):
        tree = ("iris-app v0.0.67 (/private/source)\n"
                "|-- iris-core v0.0.67\n"
                "[dev-dependencies]\n"
                "`-- helper v1\n"
                "    [build-dependencies]\n")
        checks.check_no_transitive_gpui(tree + "    `-- allowed v1\n")
        with self.assertRaisesRegex(AssertionError, "IRIS-ARCH-002") as error:
            checks.check_no_transitive_gpui(tree + "    `-- iris-media v1 (/private/source)\n")
        message = str(error.exception)
        self.assertIn("line 6", message)
        self.assertIn("iris-app [dev-dependencies] -> helper [build-dependencies] -> iris-media", message)
        self.assertIn("Remove", message)
        self.assertIn("cargo tree --offline --locked -p iris-app", message)
        self.assertIn("--target all --all-features", message)
        self.assertNotIn("iris-core", message)
        self.assertNotIn("/private", message)
        with self.assertRaisesRegex(AssertionError, "IRIS-ARCH-002") as error:
            checks.check_no_transitive_gpui("iris-media v1\nunknown prefix gpui v1 (/private/source)", "iris-media")
        self.assertIn("cargo tree --offline --locked -p iris-media", str(error.exception))
        self.assertNotIn("/private", str(error.exception))


class WorkspaceTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        result = cargo(ROOT, "metadata", "--offline", "--locked", "--no-deps", "--format-version=1")
        if result.returncode:
            raise AssertionError(result.stderr)
        cls.metadata = json.loads(result.stdout)
        cls.packages = {p["name"]: p for p in cls.metadata["packages"]}

    def test_only_one_desktop_assembles_the_player(self):
        entry = ROOT / "apps/desktop/Cargo.toml"
        self.assertEqual(Path(self.packages["iris"]["manifest_path"]), entry)
        self.assertEqual(self.metadata["workspace_default_members"], [self.packages["iris"]["id"]])
        self.assertFalse((ROOT / "crates/iris/Cargo.toml").exists())
        for key, required in (("iris", "iris-app"), ("iris", "iris-base"), ("iris", "iris-media"),
                              ("iris-app", "iris-core")):
            self.assertIn(required, {d["name"] for d in self.packages[key]["dependencies"] if not d["kind"]})

    def test_pure_domain_and_headless_application(self):
        self.assertEqual([d["name"] for d in self.packages["iris-core"]["dependencies"]], [])
        result = cargo(ROOT, "tree", "--locked", "--offline", "--target", "all", "--all-features",
                       "-p", "iris-app", "-e", "normal,build,dev", "--prefix", "none", "--format", "{p}")
        self.assertEqual(result.returncode, 0, result.stderr)
        found = {line.split()[0] for line in result.stdout.splitlines() if line}
        self.assertFalse(found & {"iris-mpv", "iris-media", "iris-plugin-host", "iris-updater", "wasmtime",
                                  "rusqlite", "libsqlite3-sys", "reqwest", "gpui"})

    def test_an_outdated_lock_is_rejected_without_rewriting(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = root / "Cargo.toml"
            lock = root / "Cargo.lock"
            (root / "src").mkdir()
            (root / "src/main.rs").write_text("fn main() {}", encoding="utf-8")
            manifest.write_text('[package]\nname="fixture"\nversion="0.0.1"\nedition="2024"\n', encoding="utf-8")
            result = cargo(root, "generate-lockfile", "--offline")
            self.assertEqual(result.returncode, 0, result.stderr)
            saved = lock.read_bytes()
            args = ("tree", "--offline", "--locked", "--workspace")
            self.assertEqual(cargo(root, *args).returncode, 0)
            manifest.write_text(manifest.read_text().replace("0.0.1", "0.0.2"), encoding="utf-8")
            result = cargo(root, *args)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("--locked", result.stderr)
            self.assertEqual(lock.read_bytes(), saved)


    def test_feature_alias_platform_and_indirect_engine_edges_are_blocked(self):
        checks.check_workspace_edges(self.packages)
        for owner, target in (("iris", "iris-mpv"), ("iris-app", "iris-mpv"),
                              ("iris-updater", "iris-core"), ("iris-core", "serde"),
                              ("iris-media", "gpui_platform_linux"), ("iris-media", "iris-app"),
                              ("iris-mpv", "gpui"), ("iris-media", "rusqlite"),
                              ("iris-app", "accesskit"), ("iris-media", "accesskit_unix"),
                              ("iris-base", "gpui_adapter-test"),
                              ("iris-plugin-sdk", "iris-app"), ("iris-base", "iris-api")):
            for kind in (None, "build", "dev"):
                with self.subTest(owner=owner, target=target, kind=kind), self.assertRaisesRegex(AssertionError, owner):
                    bad = deepcopy(self.packages)
                    bad[owner]["dependencies"].append(dict(name=target, rename="helper", kind=kind,
                                                            optional=True, target="cfg(windows)"))
                    checks.check_workspace_edges(bad)
        bad = deepcopy(self.packages)
        bad["iris-app"]["dependencies"][0]["path"] = str(ROOT / "other")
        with self.assertRaisesRegex(AssertionError, "from the workspace"):
            checks.check_workspace_edges(bad)
        for name in ("gpui", "accesskit", "accesskit_windows", "iris-mpv", "iris-media", "rusqlite", "wasmtime", "reqwest"):
            with self.subTest(name=name), self.assertRaisesRegex(AssertionError, name):
                checks.check_no_transitive_gpui(f"iris-app v0.0.67\n|-- helper v1\n|   `-- {name} v1\n")

    def test_media_tree_allows_the_decoder_but_never_loads_the_desktop(self):
        tree = checks.run_cargo_tree(checks.IRIS_MEDIA_TREE_ARGS)
        self.assertIn("iris-mpv v", tree)
        checks.check_no_transitive_gpui(tree, "iris-media")
        for name in ("iris-app", "gpui_platform_macos", "gpui", "accesskit", "accesskit_macos", "image", "iris-updater", "rusqlite"):
            with self.subTest(name=name), self.assertRaisesRegex(AssertionError, f"iris-media.*{name}"):
                checks.check_no_transitive_gpui(f"iris-media v1\n|-- helper v1\n|   `-- {name} v1", "iris-media")

    def test_desktop_panel_probe_requires_devtools(self):
        for key, value in (("required-features", []), ("required-features", ["other"]), ("kind", ["bin"])):
            bad = deepcopy(self.packages)
            probe = next(t for t in bad["iris"]["targets"] if t["name"] == "plugin_ui_probe")
            probe[key] = value
            with self.subTest(key=key, value=value), self.assertRaisesRegex(AssertionError, "plugin_ui_probe"):
                checks.check_workspace_edges(bad)

    def test_release_switches_cannot_move_to_another_module(self):
        for source in ('let key = "IRIS_CONTROL";', 'std::env::var_os(r#"IRIS_TEST_VAULT"#);',
                       'std::env::var_os("IRIS_PROBE_OUTPUT");', 'let k = "IRIS_TEST_REQUIRE_SURFACE";',
                       'const OPTION: &str = "--probe-video";', "fn debug_command() {}", "mod debug_cmd;"):
            with self.subTest(source=source):
                checks.check_control_gate("tools/dev/src/lib.rs", '#[cfg(feature = "devtools")]\n' + source)
                with self.assertRaisesRegex(AssertionError, "devtools cfg gate"):
                    checks.check_control_gate("tools/dev/src/lib.rs", source)

    def test_missing_substituted_extra_and_unresolved_icons_fail(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            icons = root / "Resources/Icons"
            icons.mkdir(parents=True)
            expected = {"play.svg": sha256(b"ok\n").hexdigest()}
            with self.assertRaisesRegex(AssertionError, "play.svg"):
                checks.check_icons(root, expected)
            (icons / "play.svg").write_bytes(b"wrong")
            with self.assertRaisesRegex(AssertionError, "play.svg"):
                checks.check_icons(root, expected)
            (icons / "play.svg").write_bytes(b"ok\r\n")
            checks.check_icons(root, expected)
            (icons / "added.svg").touch()
            with self.assertRaisesRegex(AssertionError, "added.svg"):
                checks.check_icons(root, expected)
            (icons / "added.svg").unlink()
            ui = root / "apps/desktop/src/ui"
            ui.mkdir(parents=True)
            (ui / "mod.rs").write_text('const X: &str = "Icons/stop.svg";', encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, "stop.svg"):
                checks.check_icons(root, expected)
