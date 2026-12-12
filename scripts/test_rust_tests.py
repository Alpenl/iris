"""A successful Rust process is not evidence that the intended tests ran."""
import contextlib
from importlib.util import module_from_spec, spec_from_file_location
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
import rust_tests  # noqa: E402

spec = spec_from_file_location("plugin_ci", SCRIPTS / "run-plugin-v2-ci.py")
ci = module_from_spec(spec)
spec.loader.exec_module(ci)


def output(*tests):
    rows = "".join(f"test {name} ... ok\n" for name in tests)
    unit = "test" if len(tests) == 1 else "tests"
    return (f"\nrunning {len(tests)} {unit}\n{rows}\n"
            f"test result: ok. {len(tests)} passed; 0 failed; 0 ignored; 0 measured; "
            "1 filtered out; finished in 0.03s\n")


class ResultTests(unittest.TestCase):
    def test_requires_actual_reports_for_every_successful_case(self):
        names = ("tests::read", "tests::write")
        log = output(*names)
        self.assertEqual(rust_tests.passed_tests("contracts", log.replace("\n", "\r\n")), set(names))
        self.assertEqual(rust_tests.passed_tests("single", output("test_case")), {"test_case"})
        for invalid in (
            "", output(), output("same", "same"), log + log,
            log.replace("test tests::read ... ok", "test tests::read ... ok\ntest tests::read ... ok"),
            log + "test another ... ok\n",
            log.replace("finished", "incomplete"),
            log.replace("test tests::write ... ok", ""),
            log.replace("0 ignored", "1 ignored"),
            log.replace("0 failed", "1 failed"),
            log.replace("test result: ok.", "test result: FAILED."),
            log.replace("running 2", "running 3"),
            log.replace("2 passed", "1 passed"),
        ):
            with self.subTest(invalid=invalid), self.assertRaisesRegex(ValueError, "contracts"):
                rust_tests.passed_tests("contracts", invalid)

    def test_cargo_entrypoint_rejects_a_successful_empty_filter(self):
        for code, expected in [(0, ValueError), (101, subprocess.CalledProcessError)]:
            with self.subTest(code=code), patch("sys.stdout", new_callable=io.StringIO), patch.object(
                rust_tests.subprocess, "run", return_value=subprocess.CompletedProcess(
                    ["cargo", "test"], code, stdout=output()
                )
            ), self.assertRaises(expected):
                rust_tests.run_plugin_suite("lib", {})

    def test_ignored_inventory_requires_the_libtest_footer_even_for_empty_suites(self):
        self.assertEqual(ci.ignored_names("empty", "\n0 tests, 0 benchmarks\n"), set())
        self.assertEqual(ci.ignored_names("core", "foo::bar: test\r\n\r\n1 test, 0 benchmarks\r\n"), {"foo::bar"})
        for invalid in ["", "a: test\n", "a: test\nb: test\n1 test, 0 benchmarks", "no such option"]:
            with self.subTest(invalid=invalid), self.assertRaisesRegex(RuntimeError, "inventory"):
                ci.ignored_names("inventory", invalid)


class IgnoredCoverageTests(unittest.TestCase):
    def test_prebuilt_inputs_are_the_same_from_all_working_directories(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            host = root / "crates/iris-plugin-host"
            caller = root / "caller"
            for cwd, data in ((caller, b"current"), (host, b"old"), (root, b"unverified")):
                for path in ("official/iris.guides.irisplugin", "official/iris.webdav.irisplugin",
                             "bundle/contracts/contract-c.wasm", "bundle/contracts/iris_v2_contract_guest.wasm",
                             "bundle/examples/example.irisplugin"):
                    (cwd / path).parent.mkdir(exist_ok=True, parents=True)
                    (cwd / path).write_bytes(data)

            env = {"IRIS_V2_SKIP_NATIVE_OFFICIAL_BUILD": "1", "IRIS_VERIFIED_OFFICIAL_PLUGINS": "official",
                   "IRIS_V2_PREBUILT_FIXTURES": "bundle"}
            with (contextlib.chdir(caller), patch.dict(os.environ, env), patch.object(ci, "ROOT", root),
                  patch.object(ci.subprocess, "run") as run, patch.object(
                      ci, "run_workspace_v2_tests", side_effect=InterruptedError
                  ) as suites, self.assertRaises(InterruptedError)):
                ci.main([])

            _, c_guest, rust_guest, examples = suites.call_args.args
            official = suites.call_args.kwargs["official_dir"]
            for path in (c_guest, rust_guest, examples / "example.irisplugin",
                         official / "iris.guides.irisplugin", official / "iris.webdav.irisplugin"):
                self.assertEqual((host / path).read_bytes(), b"current")
            self.assertEqual(run.call_args.kwargs["env"]["IRIS_VERIFIED_OFFICIAL_PLUGINS"], str(official))

    def test_same_named_tests_in_other_crates_do_not_cover_each_other(self):
        name = "tests::read"
        covered = {"plugin_v2_contracts": {name}}
        inventory = {("iris-plugin-host", "plugin_v2_contracts"): {name}}
        self.assertEqual(ci.audit_ignored(inventory, covered)[0]["suite"], "plugin_v2_contracts")
        inventory[("another-crate", "plugin_v2_contracts")] = {name}
        with self.assertRaisesRegex(RuntimeError, "another-crate.*tests::read"):
            ci.audit_ignored(inventory, covered)

    def test_missing_one_of_several_ignored_tests_is_not_green(self):
        inventory = {("iris-plugin-host", "lib"): {"tests::guest_contracts::new", "tests::guest_contracts::ok"}}
        with self.assertRaisesRegex(RuntimeError, "tests::guest_contracts::new"):
            ci.audit_ignored(inventory, {"lib": {"tests::guest_contracts::ok"}})

    def test_an_ignored_manual_case_is_labelled_but_never_counted_as_executed(self):
        name = "sustained_4k_scoped_transport"
        row, = ci.audit_ignored({("iris-app", "player_scoped_plugin"): {name}}, {})
        self.assertIn("test-plugin-v2-transport.py", row["manual"])
        self.assertNotIn("suite", row)
        with tempfile.TemporaryDirectory() as tmp:
            summary = Path(tmp) / "summary.md"
            with patch.dict(os.environ, GITHUB_STEP_SUMMARY=str(summary)), contextlib.redirect_stdout(io.StringIO()):
                ci.print_inventory([row, {"suite": "lib"}])
            text = summary.read_text(encoding="utf-8")
            self.assertIn("1 passed in plugin suites, 1 manual (not run)", text)
            self.assertIn(name, text)
        with self.assertRaisesRegex(RuntimeError, name):
            ci.audit_ignored({("iris-app", "lib"): {name}}, {})

    def test_wrong_target_or_duplicate_binary_cannot_replace_a_required_suite(self):
        def artefact(target, executable, **profile):
            return json.dumps({"reason": "compiler-artifact", "executable": executable,
                               "manifest_path": str(ci.ROOT / "crates/iris-plugin-host/Cargo.toml"),
                               "target": {"kind": ["test"], "name": target}, "profile": profile})

        bad = artefact("plugin_v2_examples", "/not-a-test", test=False)
        with self.assertRaisesRegex(RuntimeError, "plugin_v2_examples"):
            ci.parse_workspace_test_executables(bad)
        first = artefact("plugin_v2_examples", "/one", test=True)
        second = artefact("plugin_v2_examples", "/two", test=True)
        with self.assertRaisesRegex(RuntimeError, "Ambiguous.*plugin_v2_examples"):
            ci.parse_workspace_test_executables(first + "\n" + second)


if __name__ == "__main__":
    unittest.main()
