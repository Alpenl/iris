"""Executable boundaries for the layers actually wired into Iris Next."""
from copy import deepcopy
from hashlib import sha256
from importlib.util import module_from_spec, spec_from_file_location
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]


spec = spec_from_file_location("check_project", ROOT / "scripts/check-project.py")
checks = module_from_spec(spec)
spec.loader.exec_module(checks)


# Keep this independent of Cargo.toml and the gate. The updater has its own
# executable. No direct desktop -> updater edge or import tool is wired yet.
EXPECTED_EDGES = {
    "iris": {"iris-app", "iris-base", "iris-media", "iris-data", "iris-editor", "iris-plugin-host", "iris-updater"},
    "iris-app": {"iris-core", "iris-base"},
    "iris-core": set(),
    "iris-media": {"iris-core", "iris-base", "iris-mpv"},
    "iris-mpv": set(),
    "iris-base": set(),
    "iris-data": {"iris-core", "iris-base"},
    "iris-editor": set(),
    "iris-script": set(),
    "iris-plugin-host": {"iris-core", "iris-base", "iris-api", "iris-script"},
    "iris-cli": {"iris-api", "iris-script"},
    "iris-updater": {"iris-base"},
    "iris-pdf-worker": set(),
    "iris-api": set(),
    "iris-plugin-sdk": {"iris-api"},
}


def cargo(root, *args):
    return subprocess.run(
        ["cargo", *args], cwd=root, capture_output=True, text=True, encoding="utf-8",
        env=dict(os.environ, CARGO_NET_OFFLINE="true", RUSTUP_AUTO_INSTALL="0"),
    )


class LayerBoundaryTests(unittest.TestCase):
    """Offline Cargo metadata and tree examples, including target-specific aliases."""

    def setUp(self):
        paths = {name: ROOT / "crates" / name for name in EXPECTED_EDGES}
        paths.update({"iris": ROOT / "apps/desktop", "iris-cli": ROOT / "tools/cli"})
        self.packages = {
            owner: dict(manifest_path=str(paths[owner] / "Cargo.toml"), features={},
                        dependencies=[dict(name=name, path=str(paths[name])) for name in sorted(deps)])
            for owner, deps in EXPECTED_EDGES.items()
        }
        self.packages["iris"]["targets"] = [
            {"name": name, "kind": ["example"], "required-features": ["devtools"]}
            for name in ("plugin_ui_probe", "ui_gallery")]
        self.packages["iris"]["features"] = {"devtools": []}
        self.packages["iris-api"]["dependencies"].append(dict(name="serde"))
        self.packages["iris-script"]["dependencies"].extend([dict(name="serde"), dict(name="serde_json")])
        self.packages["iris-data"]["dependencies"].extend([dict(name="rusqlite"), dict(name="image")])

    def test_only_wired_layers_are_allowed_in_every_dependency_table(self):
        checks.check_workspace_edges(self.packages)
        for owner, allowed in EXPECTED_EDGES.items():
            pkg = self.packages[owner]
            deps = pkg["dependencies"]
            for target in sorted(EXPECTED_EDGES.keys() - allowed - {owner}):
                for kind in (None, "dev", "build"):
                    edge = dict(name=target, rename="alias", kind=kind, optional=kind != "dev", target="cfg(windows)")
                    with self.subTest(owner=owner, target=target, kind=kind), patch.dict(pkg, dependencies=deps + [edge]):
                        with self.assertRaisesRegex(AssertionError, f"alias .*{target}.*{owner} forbidden workspace"):
                            checks.check_workspace_edges(self.packages)
            for dep in deps:
                if dep["name"] not in allowed:
                    continue
                for change in (dict(kind="dev"), dict(kind="build"), dict(optional=True), dict(target="cfg(unix)")):
                    with self.subTest(owner=owner, target=dep["name"], change=change), patch.dict(dep, change):
                        with self.assertRaisesRegex(AssertionError, f"{owner} missing required.*{dep['name']}"):
                            checks.check_workspace_edges(self.packages)

    def test_the_editor_may_use_native_ui_but_no_iris_package(self):
        pkg = self.packages["iris-editor"]
        with patch.dict(pkg, dependencies=[dict(name="gpui")]):
            checks.check_workspace_edges(self.packages)
        # Unlisted names count too, so a crate added later cannot slip through.
        for target in sorted({"iris-import", "iris-future"} | EXPECTED_EDGES.keys() - {"iris-editor"}):
            for kind in (None, "dev", "build"):
                edge = dict(name=target, kind=kind)
                with self.subTest(target=target, kind=kind), patch.dict(pkg, dependencies=[dict(name="gpui"), edge]):
                    with self.assertRaisesRegex(AssertionError, f"{target}.*iris-editor forbidden workspace|"
                                                f"iris-editor forbidden workspace.*{target}"):
                        checks.check_workspace_edges(self.packages)

    def test_headless_adapters_do_not_import_each_other_or_a_desktop(self):
        for owner in ("iris-data", "iris-script", "iris-plugin-host", "iris-cli", "iris-updater", "iris-pdf-worker"):
            tree = f"{owner} v0.0.67\n" + "".join(f"|-- {dep} v0.0.1\n" for dep in sorted(EXPECTED_EDGES[owner]))
            if owner == "iris-data":
                tree += "|-- image v0.25.0\n|-- rusqlite v0.42.0\n|   `-- libsqlite3-sys v0.1.0\n"
            elif owner == "iris-pdf-worker":
                tree += "|-- libc v0.2.177\n|-- windows v0.62.2\n"
            elif owner == "iris-script":
                tree += "|-- serde v1.0.0\n|-- serde_json v1.0.0\n"
            checks.check_no_transitive_gpui(tree, owner)
            forbidden = EXPECTED_EDGES.keys() - EXPECTED_EDGES[owner] - {owner}
            forbidden.update({"gpui_platform_windows", "accesskit"})
            if owner != "iris-data":
                forbidden.update({"rusqlite", "libsqlite3-sys"})
            if owner in ("iris-pdf-worker", "iris-script", "iris-cli"):
                forbidden.update({"wasmtime", "reqwest", "image", "objc2", "cocoa"})
            for name in sorted(forbidden):
                with self.subTest(owner=owner, name=name):
                    prefix = tree + "`-- helper v1\n    [build-dependencies]\n"
                    with self.assertRaisesRegex(AssertionError, f"{owner}.*helper .* -> {name}") as error:
                        checks.check_no_transitive_gpui(prefix + f"    `-- {name} v1\n", owner)
                    self.assertIn(f"cargo tree --offline --locked -p {owner}", str(error.exception))
                    pkg = self.packages[owner]
                    edge = dict(name=name, kind="build", rename="alias", target="cfg(windows)", optional=True)
                    with patch.dict(pkg, dependencies=pkg["dependencies"] + [edge]):
                        with self.assertRaisesRegex(AssertionError, f"alias .*{name}.*{owner} forbidden"):
                            checks.check_workspace_edges(self.packages)
        for owner in ("iris-app", "iris-media"):
            with self.assertRaisesRegex(AssertionError, f"{owner}.*iris-data"):
                checks.check_no_transitive_gpui(f"{owner} v1\n`-- helper v1\n    `-- iris-data v1", owner)

    def test_prepare_covers_every_audited_tree_and_does_not_merge_their_checks(self):
        with patch.object(checks.sys, "argv", ["check-project.py", "--prepare"]), \
                patch.object(checks.subprocess, "run") as run:
            checks.main()
        prepared = [call.args[0] for call in run.call_args_list]
        for owner in ("iris-app", "iris-media", "iris-data", "iris-script", "iris-plugin-host", "iris-cli", "iris-updater", "iris-pdf-worker"):
            with self.subTest(owner=owner):
                offline = checks.TREE_ARGS[owner]
                self.assertEqual(offline[:2], ["-p", owner])
                self.assertEqual(offline.count("-p"), 1)
                selected, = (cmd for cmd in prepared if owner in cmd)
                for args in (offline, selected):
                    self.assertEqual(args[args.index("-e") + 1], "normal,build,dev")
                    self.assertEqual(args[args.index("--target") + 1], "all")
                    self.assertIn("--all-features", args)

    def test_manifest_or_source_changes_cannot_select_the_script_only_path(self):
        spec = spec_from_file_location("ci_changes", ROOT / "scripts/ci-changes.py")
        changes = module_from_spec(spec)
        spec.loader.exec_module(changes)
        crates = changes.official_crates((ROOT / changes.PLUGIN_BUILDER).read_bytes())
        scripts = ["scripts/check-project.py", "scripts/test_next_workspace.py"]
        self.assertTrue(changes.classify(scripts, crates).scripts_only)
        for owner in ("iris-app", "iris-data", "iris-script", "iris-plugin-host", "iris-cli", "iris-pdf-worker"):
            manifest = Path(self.packages[owner]["manifest_path"]).relative_to(ROOT)
            entry = manifest.parent / "src" / ("main.rs" if owner in {"iris-cli", "iris-pdf-worker"} else "lib.rs")
            for path in (manifest, entry):
                with self.subTest(path=path):
                    selection = changes.classify([*scripts, path.as_posix()], crates)
                    self.assertFalse(selection.docs_only or selection.scripts_only)
                    self.assertTrue(selection.official_plugins_changed)

    def test_audio_clock_must_be_scoped_to_desktop_tests(self):
        desktop = self.packages["iris"]
        clock = dict(name="iris-media", features=["test-audio-clock"], kind="dev")
        desktop["dependencies"].append(clock)
        checks.check_default_devtools(self.packages)
        for kind in (None, "build"):
            clock["kind"] = kind
            with self.subTest(kind=kind), self.assertRaisesRegex(AssertionError, "test-audio-clock"):
                checks.check_default_devtools(self.packages)
        clock.update(kind="dev")
        self.packages["iris-media"]["features"] = {"default": ["silent"], "silent": ["test-audio-clock"]}
        with self.assertRaisesRegex(AssertionError, "test-audio-clock"):
            checks.check_default_devtools(self.packages)

    def test_default_features_and_release_profiles_cannot_open_control_paths(self):
        checks.check_devtools_gates(self.packages, ROOT)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ("iris-data", "iris-script", "iris-plugin-host", "iris-cli", "iris-updater", "iris-pdf-worker", "iris-api"):
                with self.subTest(name=name):
                    features = {"default": ["first"], "first": ["second"], "second": ["devtools"], "devtools": []}
                    with patch.dict(self.packages[name]["features"], features):
                        with self.assertRaisesRegex(AssertionError, f"{name} enables devtools by default"):
                            checks.check_default_devtools(self.packages)
                    (root / "Cargo.toml").write_text(
                        f"[profile.release.package.{name}]\ndebug-assertions = true\n", encoding="utf-8")
                    with self.assertRaisesRegex(AssertionError, f"{name} enables debug assertions"):
                        checks.check_devtools_gates(self.packages, root)
        with patch.dict(self.packages["iris-plugin-host"]["features"], {"devtools": []}):
            with self.assertRaisesRegex(AssertionError, "iris-plugin-host must not define a devtools feature"):
                checks.check_devtools_gates(self.packages, ROOT)

    def test_renamed_target_and_build_edges_cannot_activate_diagnostics(self):
        cli = self.packages["iris-cli"]
        api = self.packages["iris-api"]
        api["features"] = {"trace": ["devtools"], "devtools": []}
        dep = cli["dependencies"][0]
        dep.update(rename="wire", uses_default_features=False, target="cfg(windows)", optional=True)
        cli["features"] = {"default": ["wire?/trace"], "devtools": ["dep:wire"]}
        checks.check_default_devtools(self.packages)
        cli["features"]["default"].append("dep:wire")
        for kind in (None, "build"):
            dep["kind"] = kind
            with self.subTest(kind=kind), self.assertRaisesRegex(AssertionError, "iris-api enables devtools"):
                checks.check_default_devtools(self.packages)
        cli["features"] = {}
        dep.update(kind="dev", optional=False, features=["trace"])
        checks.check_default_devtools(self.packages)


class DependencyDiagnosticsTests(unittest.TestCase):
    """Exercise Cargo's resolved names independently of the current checkout's graph."""

    def setUp(self):
        self.core = ROOT / "crates/iris-core"
        base = ROOT / "crates/iris-base"
        self.packages = {
            "iris-core": dict(manifest_path=str(self.core / "Cargo.toml"), dependencies=[]),
            "iris-base": dict(manifest_path=str(base / "Cargo.toml"), dependencies=[]),
            "iris-app": dict(manifest_path=str(ROOT / "crates/iris-app/Cargo.toml"),
                             dependencies=[dict(name="iris-core", path=str(self.core)),
                                           dict(name="iris-base", path=str(base))]),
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
            ([dict(name="iris-core", path=str(ROOT / "private-copy")), edges[1]], "from the workspace", 'path = "../iris-core"',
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
        for owner, normal in (("iris-api", ["serde"]), ("iris-mpv", []), ("iris-script", ["serde", "serde_json"])):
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
        self.assertEqual(Path(self.packages["iris-cli"]["manifest_path"]), ROOT / "tools/cli/Cargo.toml")
        for name in ("iris-data", "iris-script", "iris-plugin-host"):
            self.assertEqual(Path(self.packages[name]["manifest_path"]), ROOT / "crates" / name / "Cargo.toml")
        for owner, required in EXPECTED_EDGES.items():
            with self.subTest(owner=owner):
                actual = {d["name"] for d in self.packages[owner]["dependencies"] if d["name"] in self.packages
                          and not d["kind"] and not d["optional"] and not d["target"]}
                self.assertEqual(actual, required)

    def test_pure_domain_and_headless_application(self):
        self.assertEqual([d["name"] for d in self.packages["iris-core"]["dependencies"]], [])
        result = cargo(ROOT, "tree", "--locked", "--offline", "--target", "all", "--all-features",
                       "-p", "iris-app", "-e", "normal,build,dev", "--prefix", "none", "--format", "{p}")
        self.assertEqual(result.returncode, 0, result.stderr)
        found = {line.split()[0] for line in result.stdout.splitlines() if line}
        self.assertFalse(found & {"iris-mpv", "iris-media", "iris-data", "iris-script", "iris-plugin-host", "iris-updater", "wasmtime",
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
        core = next(d for d in bad["iris-app"]["dependencies"] if d["name"] == "iris-core")
        core["path"] = str(ROOT / "other")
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

    def test_pdf_worker_is_isolated_from_desktop_media_storage_and_plugin_runtime(self):
        tree = checks.run_cargo_tree(checks.TREE_ARGS["iris-pdf-worker"])
        checks.check_no_transitive_gpui(tree, "iris-pdf-worker")
        for name in ("gpui", "accesskit", "iris", "iris-app", "iris-core", "iris-data",
                     "iris-media", "iris-mpv", "iris-plugin-host", "iris-script", "wasmtime", "rusqlite", "libsqlite3-sys"):
            with self.subTest(name=name), self.assertRaisesRegex(AssertionError, f"iris-pdf-worker.*{name}"):
                checks.check_no_transitive_gpui(f"iris-pdf-worker v0.0.67\n|-- helper v1\n|   `-- {name} v1", "iris-pdf-worker")

    def test_script_vm_is_isolated_from_desktop_media_storage_and_wasmtime(self):
        tree = checks.run_cargo_tree(checks.TREE_ARGS["iris-script"])
        checks.check_no_transitive_gpui(tree, "iris-script")
        for name in ("gpui", "accesskit", "iris", "iris-app", "iris-core", "iris-data",
                     "iris-media", "iris-mpv", "iris-plugin-host", "iris-api", "iris-base",
                     "wasmtime", "rusqlite", "libsqlite3-sys", "reqwest", "image"):
            with self.subTest(name=name), self.assertRaisesRegex(AssertionError, f"iris-script.*{name}"):
                checks.check_no_transitive_gpui(f"iris-script v0.0.67\n|-- helper v1\n|   `-- {name} v1", "iris-script")
        cli_tree = checks.run_cargo_tree(checks.TREE_ARGS["iris-cli"])
        self.assertIn("iris-script v", cli_tree)
        checks.check_no_transitive_gpui(cli_tree, "iris-cli")
        for name in ("wasmtime", "gpui", "rusqlite", "iris-plugin-host"):
            with self.subTest(cli_forbidden=name), self.assertRaisesRegex(AssertionError, f"iris-cli.*{name}"):
                checks.check_no_transitive_gpui(f"iris-cli v0.0.67\n|-- iris-script v0.0.67\n|   `-- {name} v1", "iris-cli")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for rel in ("Cargo.toml", "apps/desktop/clippy.toml", "crates/iris-app/clippy.toml",
                        "crates/iris-core/clippy.toml", "crates/iris-script/clippy.toml"):
                dst = root / rel
                dst.parent.mkdir(parents=True, exist_ok=True)
                dst.write_bytes((ROOT / rel).read_bytes())
            checks.check_clippy_disallowed_configs(root)
            script_clippy = root / "crates/iris-script/clippy.toml"
            original = script_clippy.read_text(encoding="utf-8")
            for name in ("std::fs::File", "std::net::TcpStream", "std::process::Command", "std::env::var"):
                with self.subTest(clippy_disallowed=name), self.assertRaisesRegex(AssertionError, name):
                    script_clippy.write_text(original.replace(name, "removed"), encoding="utf-8")
                    checks.check_clippy_disallowed_configs(root)
            script_clippy.write_text(original, encoding="utf-8")

    def test_desktop_examples_require_devtools_and_cannot_be_removed_or_duplicated(self):
        for name in ("plugin_ui_probe", "ui_gallery"):
            for key, value in (("required-features", []), ("required-features", ["other"]),
                               ("kind", ["bin"]), ("count", 0), ("count", 2)):
                bad = deepcopy(self.packages)
                targets = bad["iris"]["targets"]
                probe = next(t for t in targets if t["name"] == name)
                if key == "count":
                    targets.remove(probe)
                    targets.extend([probe] * value)
                else:
                    probe[key] = value
                with self.subTest(example=name, key=key, value=value), self.assertRaisesRegex(AssertionError, name):
                    checks.check_workspace_edges(bad)

    def test_release_switches_cannot_move_to_another_module(self):
        for source in ('let key = "IRIS_CONTROL";', 'std::env::var_os(r#"IRIS_TEST_VAULT"#);',
                       'std::env::var_os("IRIS_PROBE_OUTPUT");', 'let k = "IRIS_TEST_REQUIRE_SURFACE";',
                       'const OP: &str = "--probe-profile";', 'let p = r#"--dev-profile"#;',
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


if __name__ == "__main__":
    unittest.main()
