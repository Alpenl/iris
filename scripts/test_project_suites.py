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
        required = ("test_package.py", "test_iris_plugin_cli.py", "test_plugin_ui_harness.py")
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

    def test_explicit_platform_skip_is_reported(self):
        self.write("test_platform.py", """
            import unittest
            class PlatformTests(unittest.TestCase):
                @unittest.skip("different platform")
                def test_platform(self):
                    self.fail("should not run")
        """)
        proc = self.project("--python-unit-suite", "scripts/test_platform.py")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("skipped=1", proc.stderr)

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
