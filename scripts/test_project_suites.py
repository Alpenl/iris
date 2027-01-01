"""Exercise Python suite discovery and isolated runs without recursively running the whole gate."""
import contextlib
from importlib.util import module_from_spec, spec_from_file_location
import io
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest


SCRIPT = Path(__file__).with_name("check-project.py")
spec = spec_from_file_location("check_project", SCRIPT)
check_project = module_from_spec(spec)
spec.loader.exec_module(check_project)


class ProjectSuiteTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.scripts = self.root / "scripts"
        self.scripts.mkdir()
        shutil.copyfile(SCRIPT, self.scripts / SCRIPT.name)

    def write(self, name, body):
        path = self.scripts / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(textwrap.dedent(body), encoding="utf-8")

    def project(self, *args):
        return subprocess.run(
            [sys.executable, "-B", "scripts/check-project.py", *args],
            cwd=self.root, capture_output=True, text=True, encoding="utf-8", errors="replace",
        )

    def test_only_immediate_unit_modules_are_discovered_and_selectable(self):
        excluded = (
            "test-window-interactions.py",
            "test-plugin-v2.py",
            "tests/test_fixture.py",
            "release/test_publish.py",
            "suite_helper.py",
        )
        for name in (*excluded, "test_z.py", "test_a.py"):
            self.write(name, 'raise RuntimeError("unexpected import")')
        (self.scripts / "test_directory.py").mkdir()
        self.assertEqual(
            check_project.discover_python_unit_suites(self.root),
            ["scripts/test_a.py", "scripts/test_z.py"],
        )
        for name in (*excluded, "../scripts/test_z.py", "test_missing.py"):
            with self.subTest(name=name):
                proc = self.project("--python-unit-suite", f"scripts/{name}")
                self.assertEqual(proc.returncode, 2, proc.stderr)
                self.assertIn("scripts/test_*.py", proc.stderr)
                self.assertNotIn("unexpected import", proc.stderr)

    def test_normal_gate_rejects_empty_discovery_and_renamed_baselines(self):
        required = (
            "test_package.py", "test_official_source.py", "test_iris_plugin_cli.py", "test_plugin_ui_harness.py",
            "test_iris_handoff.py", "test_iris_maintenance.py", "test_official_packages.py", "test_viewer_starter.py",
            "test_account_uia.py", "test_diagnostics_uia.py",
            "test_iris_governance.py", "test_iris_evidence.py", "test_user_docs.py",
            "test_next_workspace.py", "test_legacy_snapshot.py", "test_component_probe.py",
            "test_probe_settings.py", "test_video_probe.py", "test_plugin_ui_probe.py", "test_webdav_probe.py",
            "test_gallery_uia.py", "test_animation_uia.py", "test_slideshow_uia.py", "test_library_uia.py",
            "test_photo_marks_uia.py", "test_recovery_uia.py", "test_dev.py", "test_playback_probes.py",
            "test_profile_uia.py", "test_forward_uia.py", "test_workspace_uia.py", "test_folder_skip_uia.py",
            "test_resume_uia.py",
            "test_feedback_uia.py", "test_ui_gallery.py",
            "test_update_preference.py", "test_preview_next_checks.py",
            "test_sdk_reference.py",
            "test_linux_atspi.py", "test_profile_restart.py", "test_community_recovery.py",
            "test_community_topics.py", "test_profile_maintenance.py", "test_probe_drivers.py",
            "test_bench_video_interaction.py", "test_ci_summary.py",
            "test_redelivery.py", "test_site_preview.py",
            "test_next_install.py", "test_next_candidate.py", "test_next_preview.py", "test_verify_payload.py",
            "test_community_plugins.py", "test_windows_uia.py", "test_timeline_probe.py", "test_fetch_media_sdk.py",
        )
        empty = self.project()
        self.assertNotEqual(empty.returncode, 0)
        self.assertIn("(none)", empty.stdout)
        self.assertIn("-B scripts/check-project.py", empty.stderr)
        for name in required:
            self.assertIn(f"scripts/{name}", empty.stderr)
            self.write(name, "")
        for name in required:
            with self.subTest(name=name):
                renamed = self.scripts / "test_renamed.py"
                (self.scripts / name).rename(renamed)
                proc = self.project()
                renamed.rename(self.scripts / name)
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn(f"Missing required Python unit suites: scripts/{name}", proc.stderr)

    def test_new_suite_runs_once_with_package_imports_and_keeps_stdout(self):
        self.write("helper.py", 'MESSAGE = "fixture stdout"')
        self.write("test_new.py", """
            from .helper import MESSAGE
            import unittest
            class Example(unittest.TestCase):
                def test_import(self):
                    self.assertEqual(__name__, "scripts.test_new")
                    print(MESSAGE)
        """)
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            for suite in check_project.discover_python_unit_suites(self.root):
                check_project.run_python_unit_suite(suite, cwd=self.root)
        self.assertEqual(output.getvalue().count("fixture stdout"), 1)
        self.assertIn("--python-unit-suite scripts/test_new.py", output.getvalue())

    def test_new_failure_reports_the_command_and_original_output(self):
        self.write("test_new.py", """
            import unittest
            class Example(unittest.TestCase):
                def test_example(self):
                    print("before failure")
                    self.fail("new suite failed")
        """)
        output = io.StringIO()
        with contextlib.redirect_stderr(output), self.assertRaises(subprocess.CalledProcessError) as error:
            check_project.run_python_unit_suite("scripts/test_new.py", cwd=self.root)
        self.assertIn("AssertionError: new suite failed", error.exception.output)
        self.assertIn("before failure", output.getvalue())
        self.assertIn("AssertionError: new suite failed", output.getvalue())
        self.assertIn("scripts/check-project.py --python-unit-suite scripts/test_new.py", output.getvalue())

    def test_empty_modules_and_unfinished_imports_fail_even_on_python_311(self):
        for body, failure in (
            ("import unittest", "No unittest cases found"),
            ('raise RuntimeError("broken import")', "RuntimeError: broken import"),
            ("raise SystemExit(0)", "exited before unittest finished"),
            ('def load_tests(*args): raise ValueError("loader error")', "ValueError: loader error"),
        ):
            with self.subTest(body=body):
                self.write("test_bad.py", body)
                proc = self.project("--python-unit-suite", "scripts/test_bad.py")
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn(failure, proc.stderr)

    def test_no_executed_cases_is_not_success(self):
        for skip in (
            '@unittest.skip("different platform")\ndef test_skip(self): pass',
            '@classmethod\ndef setUpClass(cls): raise unittest.SkipTest("different platform")\n'
            'def test_skip(self): pass',
            'def test_skip(self):\n    with self.subTest(platform=1): self.skipTest("unavailable")',
        ):
            with self.subTest(skip=skip):
                self.write("test_platform.py", "import unittest\nclass PlatformTests(unittest.TestCase):\n"
                           + textwrap.indent(skip, "    "))
                proc = self.project("--python-unit-suite", "scripts/test_platform.py")
                self.assertNotEqual(proc.returncode, 0, proc.stderr)
                self.assertIn("No unittest cases executed", proc.stderr)
                self.assertNotIn("OK (skipped", proc.stderr)

    def test_explicit_platform_skips_are_reported_alongside_executed_cases(self):
        self.write("test_platform.py", """
            import unittest
            class PlatformTests(unittest.TestCase):
                @unittest.skip("different platform")
                def test_platform(self):
                    self.fail("should not run")
                def test_portable(self):
                    with self.subTest(platform=1):
                        self.skipTest("unavailable")
                    with self.subTest(platform=2):
                        self.assertTrue(True)
        """)
        proc = self.project("--python-unit-suite", "scripts/test_platform.py")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("skipped=2", proc.stderr)

    def test_new_source_roots_enforce_existing_rust_policies(self):
        for name in ("apps/desktop", "tools/import", "sdk/api", "contracts/guest", "plugins/bundled/guides"):
            source = self.root / name / "src/lib.rs"
            source.parent.mkdir(parents=True)
            for snippet, expected in (
                ("std::thread::spawn(|| {});", "unregistered OS thread"),
                ("state.lock().unwrap();", "unwraps a lock"),
                ("#[allow(clippy::disallowed_types)] fn bypass() {}", "suppresses"),
            ):
                with self.subTest(source=name, snippet=snippet):
                    source.write_text(snippet, encoding="utf-8")
                    with self.assertRaisesRegex(AssertionError, expected) as error:
                        check_project.check_rust_sources(self.root)
                    self.assertIn(str(source.relative_to(self.root)), str(error.exception))
            source.write_text("#[cfg(test)] fn test() { state.lock().unwrap(); }", encoding="utf-8")
            check_project.check_rust_sources(self.root)

    def test_new_desktop_sources_keep_platform_and_module_boundaries(self):
        src = self.root / "apps/desktop/src"
        (src / "ui").mkdir(parents=True)
        ui = src / "ui/mod.rs"
        ui.write_text('#[cfg(target_os = "linux")] fn bad() {}', encoding="utf-8")
        with self.assertRaisesRegex(AssertionError, "target_os"):
            check_project.check_rust_sources(self.root)
        ui.write_text("use crate::state::Window;", encoding="utf-8")
        (src / "lib.rs").write_text("mod ui;\nmod state;", encoding="utf-8")
        state = src / "state.rs"
        state.write_text("use crate::ui::Button;", encoding="utf-8")
        with self.assertRaisesRegex(AssertionError, "New cycle edges"):
            check_project.check_rust_sources(self.root)
        state.write_text("pub struct Window;", encoding="utf-8")
        check_project.check_rust_sources(self.root)

    def test_unregistered_packages_do_not_escape_workspace_checks(self):
        known = self.root / "crates/iris/Cargo.toml"
        known.parent.mkdir(parents=True)
        known.write_text('[package]\nname = "iris"\n', encoding="utf-8")
        packages = {"iris": {"manifest_path": str(known)}}
        for name in ("apps/desktop", "sdk/api", "tools/cli", "contracts/guest", "plugins/bundled/a"):
            manifest = self.root / name / "Cargo.toml"
            manifest.parent.mkdir(parents=True)
            manifest.write_text('[package]\nname = "extra"\n', encoding="utf-8")
            with self.subTest(name=name):
                with self.assertRaisesRegex(AssertionError, name):
                    check_project.check_workspace_manifests(self.root, packages)
                manifest.unlink()
        check_project.check_workspace_manifests(self.root, packages)

    def test_report_mode_is_exclusive_and_never_falls_back_to_normal_checks(self):
        report = self.root / "report.json"
        report.write_text('{"version": 0, "reports": []}', encoding="utf-8")
        mode = "--future-incompat-report"
        valid = self.project(mode, str(report))
        self.assertEqual(valid.returncode, 0, valid.stderr)
        for args in (
            ("--unknown",), ("--future-incompat", str(report)), (mode,), (mode, ""),
            (mode, str(report), "--python-unit-suite", "scripts/test_new.py"),
        ):
            with self.subTest(args=args):
                proc = self.project(*args)
                self.assertEqual(proc.returncode, 2, proc.stderr)
                self.assertNotIn("Python unit suites", proc.stdout)


if __name__ == "__main__":
    unittest.main()
