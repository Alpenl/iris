"""Positive, negative, exact-line, and removed-rule tests for Iris architecture lint rules (M0-3g)."""

from __future__ import annotations

from importlib.util import module_from_spec, spec_from_file_location
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


def _load_check_project():
    path = ROOT / "scripts/check-project.py"
    spec = spec_from_file_location("iris_check_project_arch_rules", path)
    module = module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)
    return module


CHECK = _load_check_project()


class ArchitectureRuleCatalogTests(unittest.TestCase):
    def test_list_rules_cli_covers_static_type_and_behavior_rules(self):
        proc = subprocess.run(
            [sys.executable, "-B", "scripts/check-project.py", "--list-rules"],
            cwd=ROOT,
            check=True,
            capture_output=True,
            text=True,
            encoding="utf-8",
        )
        payload = json.loads(proc.stdout)
        rules = payload["rules"]
        by_code = {entry["code"]: entry for entry in rules}
        self.assertEqual(len(by_code), len(rules), "duplicate rule code in RULE_CATALOG")

        expected_static = {f"IRIS-ARCH-{i:03d}" for i in range(1, 11)}
        self.assertEqual(set(payload["required_static_rules"]), expected_static)
        self.assertTrue(expected_static <= by_code.keys())
        self.assertIn("IRIS-UI-001", by_code)
        self.assertEqual(by_code["IRIS-UI-001"]["enforcement"], "behavior")

        type_rules = [r for r in rules if r["enforcement"] == "type"]
        type_summaries = " ".join(r["summary"] for r in type_rules)
        for boundary in ("PlaybackView", "SelectedFile", "ReadHandle"):
            self.assertIn(boundary, type_summaries)

        for entry in rules:
            self.assertIn(entry["enforcement"], ("static", "type", "behavior"))
            self.assertTrue(entry["summary"].strip())
            self.assertTrue(entry["hint"].strip())
            self.assertTrue(entry["targets"])
            for target in entry["targets"]:
                self.assertTrue((ROOT / target).exists(), f"{entry['code']} target missing: {target}")

    def test_removed_static_rule_fails_closed(self):
        all_static = set(CHECK.REQUIRED_STATIC_RULES)
        CHECK.verify_rule_registry(all_static)
        for omitted in sorted(all_static):
            with self.subTest(omitted=omitted):
                with self.assertRaisesRegex(AssertionError, rf"IRIS-ARCH-REGISTRY.*{omitted}"):
                    CHECK.verify_rule_registry(all_static - {omitted})
        with self.assertRaisesRegex(AssertionError, r"IRIS-ARCH-REGISTRY.*unknown"):
            CHECK.verify_rule_registry(all_static | {"IRIS-ARCH-999"})

    def test_behavior_and_type_boundaries_are_linked_to_live_code(self):
        oracle = (ROOT / "apps/desktop/examples/ui_gallery/fault_oracle.rs").read_text(encoding="utf-8")
        semantic = (ROOT / "apps/desktop/src/ui/semantic_control.rs").read_text(encoding="utf-8")
        self.assertIn("Fault::Name", oracle)
        self.assertIn("fn verify(", oracle)
        self.assertIn("SemanticControlDescriptor", semantic)
        self.assertIn("MissingLabel", semantic)
        selected_file = (ROOT / "crates/iris-base/src/fs_util/selected_file.rs").read_text(encoding="utf-8")
        read_handle = (ROOT / "crates/iris-app/src/resources.rs").read_text(encoding="utf-8")
        self.assertIn("pub struct SelectedFile", selected_file)
        self.assertIn("pub struct ReadHandle", read_handle)


class ArchitectureRuleEnforcementTests(unittest.TestCase):
    def test_thread_spawn_aliases_vs_legal_symbols_and_exact_line(self):
        rel = Path("apps/desktop/src/worker.rs")
        prefix = (
            "// header comment\n"
            "#[cfg(test)]\n"
            "mod tests {\n"
            "    fn ignored() { let _ = std::thread::spawn(|| {}); }\n"
            "}\n"
            'const NOTE: &str = "line 6\nline 7";\n'
        )
        # Prefix occupies lines 1..7; code starts at line 8.
        negatives = [
            (
                "use std::thread as t;\nfn run() {\n    let _ = t::spawn(|| {});\n}\n",
                10,
            ),
            (
                "use std::thread::Builder as B;\nfn run() { let _ = B::new(); }\n",
                8,
            ),
            (
                "use std::thread::{self as s};\nfn run() {\n    s::scope(|_| {});\n}\n",
                10,
            ),
        ]
        for snippet, expected_line in negatives:
            with self.subTest(snippet=snippet):
                with self.assertRaises(AssertionError) as ctx:
                    CHECK.check_thread_spawns(rel, prefix + snippet)
                msg = str(ctx.exception)
                self.assertIn(f"IRIS-ARCH-005 {rel.as_posix()}:{expected_line}:", msg)
                self.assertIn("iris_base::rt::{spawn_thread, spawn_thread_named}", msg)

        positives = [
            "fn ok() { let thread = Worker::new(); thread.spawn(); }\n",
            "fn ok() { let spawn = 1; let _ = spawn; }\n",
            "use crate::my_thread as t;\nfn ok() { t::spawn(); }\n",
            "use std::thread as t;\nfn ok() { t::yield_now(); }\n",
        ]
        for snippet in positives:
            with self.subTest(positive=snippet):
                CHECK.check_thread_spawns(rel, prefix + snippet)

    def test_split_lock_unwrap_vs_shadowed_and_legal_with_exact_line(self):
        rel = Path("crates/iris-app/src/state.rs")
        prefix = (
            "/* block\n   comment */\n"
            "#[cfg(test)]\n"
            "mod tests {\n"
            "    fn ok() { let g = m.lock(); g.unwrap(); }\n"
            "}\n"
        )
        # Prefix occupies lines 1..6; code starts at line 7.
        negatives = [
            (
                "fn bad(m: &Mutex<u8>) {\n    let g = m.lock();\n    let _v = g.unwrap();\n}\n",
                9,
            ),
            (
                'fn bad(lock: &RwLock<u8>) {\n    let r: Result<_, _> = lock.read();\n    let _ = r.expect("x");\n}\n',
                9,
            ),
            (
                "fn bad(m: &Mutex<u8>) {\n    let _ = m.lock().unwrap();\n}\n",
                8,
            ),
        ]
        for snippet, expected_line in negatives:
            with self.subTest(snippet=snippet):
                with self.assertRaises(AssertionError) as ctx:
                    CHECK.check_lock_poisoning(rel, prefix + snippet)
                msg = str(ctx.exception)
                self.assertIn(f"IRIS-ARCH-004 {rel.as_posix()}:{expected_line}:", msg)
                self.assertIn("PoisonError::into_inner", msg)

        positives = [
            "fn ok(m: &Mutex<u8>) { let g = m.lock(); let g = Some(1); let _ = g.unwrap(); }\n",
            "fn ok() { let guard = compute(); let _ = guard.unwrap(); }\n",
            "fn ok(m: &Mutex<u8>) { let _ = m.lock().unwrap_or_else(PoisonError::into_inner); }\n",
        ]
        for snippet in positives:
            with self.subTest(positive=snippet):
                CHECK.check_lock_poisoning(rel, prefix + snippet)

    def test_workspace_edges_and_transitive_gpui_codes(self):
        fake_pkgs = {
            "iris-app": {
                "name": "iris-app",
                "manifest_path": str(ROOT / "crates/iris-app/Cargo.toml"),
                "dependencies": [
                    {"name": "iris-core", "path": str(ROOT / "crates/iris-core")},
                    {"name": "iris-base", "path": str(ROOT / "crates/iris-base")},
                    {"name": "gpui", "rename": "ui_alias"},
                ],
                "targets": [],
            },
            "iris-core": {
                "name": "iris-core",
                "manifest_path": str(ROOT / "crates/iris-core/Cargo.toml"),
                "dependencies": [],
                "targets": [],
            },
            "iris-base": {
                "name": "iris-base",
                "manifest_path": str(ROOT / "crates/iris-base/Cargo.toml"),
                "dependencies": [],
                "targets": [],
            },
        }
        with self.assertRaises(AssertionError) as ctx:
            CHECK.check_workspace_edges(fake_pkgs)
        self.assertIn("IRIS-ARCH-001", str(ctx.exception))
        self.assertIn("ui_alias (package gpui)", str(ctx.exception))

        tree = "iris-app v0.0.67\n└── helper v0.1.0\n    └── gpui v0.3.0\n"
        with self.assertRaises(AssertionError) as ctx:
            CHECK.check_no_transitive_gpui(tree, "iris-app")
        self.assertIn("IRIS-ARCH-002 cargo tree line 3:", str(ctx.exception))

    def test_module_cycle_disallowed_suppression_ui_target_os_and_devtools_codes(self):
        # IRIS-ARCH-003: module cycle
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            src = root / "demo/src"
            src.mkdir(parents=True)
            (src / "lib.rs").write_text("mod a;\nmod b;\n", encoding="utf-8")
            (src / "a.rs").write_text("use crate::b;\n", encoding="utf-8")
            (src / "b.rs").write_text("use crate::a;\n", encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, r"IRIS-ARCH-003"):
                CHECK.check_module_cycle_ratchet(root, baseline={})

        # IRIS-ARCH-006: disallowed suppression + exact line
        sup_rel = Path("apps/desktop/src/demo.rs")
        sup_src = "fn a() {}\n// comment\n#[allow(clippy::disallowed_methods)]\nfn b() {}\n"
        with self.assertRaises(AssertionError) as ctx:
            CHECK.check_disallowed_lint_suppressions(sup_rel, sup_src)
        self.assertIn("IRIS-ARCH-006 apps/desktop/src/demo.rs:3:", str(ctx.exception))
        CHECK.check_disallowed_lint_suppressions(sup_rel, "// #[allow(clippy::disallowed_methods)]\nfn ok() {}\n")

        # IRIS-ARCH-007: UI target_os scatter + exact line
        ui_rel = Path("apps/desktop/src/ui/demo.rs")
        ui_src = "fn a() {}\n// target_os in comment is ok\n#[cfg(target_os = \"macos\")]\nfn b() {}\n"
        with self.assertRaises(AssertionError) as ctx:
            CHECK.check_ui_target_os(ui_rel, ui_src)
        self.assertIn("IRIS-ARCH-007 apps/desktop/src/ui/demo.rs:3:", str(ctx.exception))
        self.assertIn("apps/desktop/src/platform/", str(ctx.exception))
        CHECK.check_ui_target_os(ui_rel, "// target_os mentioned in comment only\nfn ok() {}\n")

        # IRIS-ARCH-008: missing devtools gate + exact line
        dev_rel = "apps/desktop/src/startup.rs"
        dev_src = (
            "#[cfg(feature = \"devtools\")]\n"
            "fn gated() { let _ = \"IRIS_CONTROL\"; }\n"
            "fn leaked() {\n"
            "    let _ = std::env::var_os(\"IRIS_CONTROL\");\n"
            "}\n"
        )
        with self.assertRaises(AssertionError) as ctx:
            CHECK.check_control_gate(dev_rel, dev_src)
        self.assertIn("IRIS-ARCH-008 apps/desktop/src/startup.rs:4:", str(ctx.exception))
        self.assertIn('cfg(feature = "devtools")', str(ctx.exception))
        CHECK.check_control_gate(dev_rel, '#[cfg(feature = "devtools")]\nfn ok() { let _ = "IRIS_CONTROL"; }\n')

    def test_thread_role_registry_and_parity_codes(self):
        # IRIS-ARCH-009: live repo passes; missing role, retired role, or name mismatch fails.
        CHECK.check_thread_role_registry(ROOT)
        rt_src = 'thread_roles! {\n    Alpha => ("iris-alpha", Some(1)),\n    Beta => ("iris-beta", None),\n}\n'
        good_doc = (
            "## 6. 并发模型\n\n"
            "| `ThreadRole` | 线程名 / 前缀 |\n|---|---|\n"
            "| `Alpha` | `iris-alpha` |\n"
            "| `Beta` | `iris-beta` |\n\n## 7. 依赖\n"
        )
        CHECK.check_thread_role_registry_sources(rt_src, good_doc)
        for label, bad_doc in (
            ("missing_role", good_doc.replace("| `Beta` | `iris-beta` |\n", "")),
            ("retired_role", good_doc.replace("## 7.", "| `Legacy` | `iris-legacy` |\n\n## 7.")),
            ("name_mismatch", good_doc.replace("`iris-beta`", "`iris-wrong`")),
        ):
            with self.subTest(label=label), self.assertRaisesRegex(AssertionError, r"IRIS-ARCH-009"):
                CHECK.check_thread_role_registry_sources(rt_src, bad_doc)

        # IRIS-ARCH-010: bounded_json depth drift & Bidi drift
        with self.assertRaisesRegex(AssertionError, r"IRIS-ARCH-010"):
            CHECK.check_bounded_json_in_sync(
                "pub const JSON_DEPTH_LIMIT: usize = 32;",
                "",
                "pub const JSON_DEPTH_LIMIT: usize = 64;",
            )
        with self.assertRaisesRegex(AssertionError, r"IRIS-ARCH-010"):
            CHECK.check_bidi_parity_sources(
                "pub fn is_bidi_format(c: char) -> bool { matches!(c, '\\u{202A}') }",
                "pub fn is_bidi_control(c: char) -> bool { matches!(c, '\\u{202B}') }",
            )


if __name__ == "__main__":
    unittest.main()
