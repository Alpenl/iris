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
import run_evidence  # noqa: E402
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

    def test_allow_ignored_permits_ignored_only_when_explicit_and_still_requires_passes(self):
        mixed = (
            "\nrunning 3 tests\n"
            "test text::tests::alpha ... ok\n"
            "test text::tests::beta ... ok\n"
            "test text::tests::bench ... ignored\n\n"
            "test result: ok. 2 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.02s\n"
        )
        with self.assertRaisesRegex(ValueError, "worker"):
            rust_tests.passed_tests("worker", mixed)
        self.assertEqual(
            rust_tests.passed_tests("worker", mixed, allow_ignored=True),
            {"text::tests::alpha", "text::tests::beta"},
        )
        only_ignored = (
            "\nrunning 1 test\n"
            "test text::tests::bench ... ignored\n\n"
            "test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
        )
        with self.assertRaisesRegex(ValueError, "worker"):
            rust_tests.passed_tests("worker", only_ignored, allow_ignored=True)
        mismatched_total = mixed.replace("running 3 tests", "running 4 tests")
        with self.assertRaisesRegex(ValueError, "worker"):
            rust_tests.passed_tests("worker", mismatched_total, allow_ignored=True)

    def test_require_filter_coverage_rejects_any_zero_hit_filter_and_nested_masking(self):
        filters = (
            "platform::pdf",
            "ui::document",
            "ui::sources::session::tests::m0_6c",
            "ui::media_keys",
        )
        all_names = {
            "platform::pdf::tests::renders",
            "ui::document::tests::zooms",
            "ui::sources::session::tests::m0_6c_webdav_pdf",
            "ui::media_keys::route::tests::routes",
        }
        rust_tests.require_filter_coverage("iris", all_names, filters)
        for dropped in sorted(all_names):
            missing_prefix = next(f for f in filters if dropped.startswith(f))
            with self.subTest(dropped=dropped), self.assertRaisesRegex(ValueError, missing_prefix):
                rust_tests.require_filter_coverage("iris", all_names - {dropped}, filters)
        # Nested prefix match cannot satisfy both parent and child filters simultaneously.
        with self.assertRaisesRegex(ValueError, r"ui::document"):
            rust_tests.require_filter_coverage(
                "iris",
                {"ui::document::policy::tests::only_child"},
                ("ui::document", "ui::document::policy"),
            )

    def test_cli_main_enforces_filter_coverage_and_allow_ignored(self):
        argv = [
            "-p", "iris", "--bin", "iris",
            "--filter", "platform::pdf",
            "--filter", "ui::document",
            "--filter", "ui::sources::session::tests::m0_6c",
            "--filter", "ui::media_keys",
        ]
        full_log = output(
            "platform::pdf::tests::renders",
            "ui::document::tests::zooms",
            "ui::sources::session::tests::m0_6c_webdav_pdf",
            "ui::media_keys::route::tests::routes",
        )
        with patch("sys.stdout", new_callable=io.StringIO), patch.object(
            rust_tests.subprocess,
            "run",
            return_value=subprocess.CompletedProcess(["cargo", "test"], 0, stdout=full_log),
        ) as mock_run:
            self.assertEqual(rust_tests.main(argv), 0)
        self.assertEqual(
            mock_run.call_args.args[0],
            [
                "cargo", "test", "--locked", "-p", "iris", "--bin", "iris", "--",
                "platform::pdf", "ui::document", "ui::sources::session::tests::m0_6c", "ui::media_keys",
                "--format=pretty", "--color=never",
            ],
        )

        # Counterexample: 3 of 4 filters pass and exit code is 0, but m0_6c matched 0 tests.
        missing_one = output(
            "platform::pdf::tests::renders",
            "ui::document::tests::zooms",
            "ui::media_keys::route::tests::routes",
        )
        for bad_log, pattern in (
            (missing_one, r"ui::sources::session::tests::m0_6c"),
            (output(), r"nonempty libtest run"),
        ):
            with self.subTest(pattern=pattern), patch("sys.stdout", new_callable=io.StringIO), patch.object(
                rust_tests.subprocess,
                "run",
                return_value=subprocess.CompletedProcess(["cargo", "test"], 0, stdout=bad_log),
            ), self.assertRaisesRegex(ValueError, pattern):
                rust_tests.main(argv)

        # --features devtools --bin iris --allow-ignored forwards features and accepts ignored benches.
        devtools_log = (
            "\nrunning 2 tests\n"
            "test ui::document::tests::zooms ... ok\n"
            "test ui::study::tests::bench ... ignored, benchmark\n\n"
            "test result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.05s\n"
        )
        with patch("sys.stdout", new_callable=io.StringIO), patch.object(
            rust_tests.subprocess,
            "run",
            return_value=subprocess.CompletedProcess(["cargo", "test"], 0, stdout=devtools_log),
        ) as mock_run:
            self.assertEqual(
                rust_tests.main(["-p", "iris", "--features", "devtools", "--bin", "iris", "--allow-ignored"]),
                0,
            )
        self.assertEqual(
            mock_run.call_args.args[0],
            [
                "cargo", "test", "--locked", "-p", "iris", "--features", "devtools",
                "--bin", "iris", "--", "--format=pretty", "--color=never",
            ],
        )

    def test_check_workflow_guards_pdf_document_and_gallery_tests_on_all_three_platforms(self):
        workflow = (SCRIPTS.parent / ".github/workflows/check.yml").read_text(encoding="utf-8")
        self.assertNotIn("cargo test --locked -p iris -- platform::pdf", workflow)
        self.assertNotIn("cargo test --locked -p iris-pdf-worker\n", workflow)
        self.assertNotIn("cargo test --locked -p iris --features devtools --bin iris --example ui_gallery", workflow)
        jobs_section = workflow.split("\njobs:\n", 1)[1]
        for job_key in ("linux-native", "macos", "windows"):
            marker = f"\n  {job_key}:\n"
            start = jobs_section.index(marker) + len(marker)
            # Scan until the next top-level 2-space job key.
            lines = jobs_section[start:].splitlines()
            block_lines = []
            for line in lines:
                if line.startswith("  ") and not line.startswith("    ") and line.rstrip().endswith(":"):
                    break
                block_lines.append(line)
            block = "\n".join(block_lines)
            with self.subTest(job=job_key):
                for snippet in (
                    "scripts/rust_tests.py -p iris-pdf-worker --bin iris-pdf-worker --allow-ignored",
                    "scripts/rust_tests.py -p iris-pdf-worker --test worker_e2e",
                    "scripts/rust_tests.py -p iris --bin iris",
                    "--filter platform::pdf",
                    "--filter ui::document",
                    "--filter ui::sources::session::tests::m0_6c",
                    "--filter ui::media_keys",
                    "scripts/rust_tests.py -p iris --features devtools --bin iris --allow-ignored",
                    "scripts/rust_tests.py -p iris --features devtools --example ui_gallery",
                ):
                    self.assertIn(snippet, block)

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

            env = {"GITHUB_ACTIONS": "false", "IRIS_V2_SKIP_NATIVE_OFFICIAL_BUILD": "1",
                   "IRIS_VERIFIED_OFFICIAL_PLUGINS": "official",
                   "IRIS_V2_PREBUILT_FIXTURES": "bundle"}
            # Keep stdlib subprocess intact. Python on Windows can run `ver`
            # through it while gathering platform.machine() for the receipt.
            with (contextlib.chdir(caller), patch.dict(os.environ, env), patch.object(ci, "ROOT", root),
                  patch.object(run_evidence, "source_state", return_value=("a" * 40, False)),
                  patch.object(ci, "subprocess") as processes, patch.object(
                      ci, "run_workspace_v2_tests", side_effect=InterruptedError
                  ) as suites, self.assertRaises(InterruptedError)):
                ci.main([])

            for kind in ("jit-smoke", "ignored-tests"):
                record, result = run_evidence.load_evidence(root / f"target/v2-ci/{kind}.json", kind)
                self.assertIsNone(result)
                self.assertEqual(record["reason"], "interrupted")
            _, c_guest, rust_guest, examples = suites.call_args.args
            official = suites.call_args.kwargs["official_dir"]
            for path in (c_guest, rust_guest, examples / "example.irisplugin",
                         official / "iris.guides.irisplugin", official / "iris.webdav.irisplugin"):
                self.assertEqual((host / path).read_bytes(), b"current")
            self.assertEqual(processes.run.call_args.kwargs["env"]["IRIS_VERIFIED_OFFICIAL_PLUGINS"], str(official))

    def test_verified_smoke_and_exact_ignored_cases_are_published_together(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        host = root / "crates/iris-plugin-host"
        host.mkdir(parents=True)
        manifest = root / "examples/plugins/demo/plugin.json"
        manifest.parent.mkdir(parents=True)
        manifest.write_text('{"id":"example.demo"}')
        for fixture in ("official/iris.guides.irisplugin", "official/iris.webdav.irisplugin",
                        "bundle/contracts/contract-c.wasm", "bundle/contracts/iris_v2_contract_guest.wasm",
                        "bundle/examples/example.demo.irisplugin"):
            path = root / fixture
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(fixture.encode())
        env = {"IRIS_V2_SKIP_NATIVE_OFFICIAL_BUILD": "1", "IRIS_VERIFIED_OFFICIAL_PLUGINS": str(root / "official"),
               "IRIS_V2_PREBUILT_FIXTURES": str(root / "bundle"), "CARGO_TARGET_DIR": str(root / "build")}
        executable = root / "build/debug" / ("iris.exe" if os.name == "nt" else "iris")
        executable.parent.mkdir(parents=True)
        executable.write_bytes(b"iris")
        bins = {("iris-plugin-host", name): host / name for name in ci.PLUGIN_SUITES}
        bins["iris-app", "player_scoped_plugin"] = root / "player_scoped_plugin"
        for binary in bins.values():
            binary.write_bytes(binary.name.encode())
        inventory = {("iris-plugin-host", "lib"): {"tests::guest_contracts::case"},
                     ("iris-app", "player_scoped_plugin"): {"sustained_4k_scoped_transport"}}
        index = json.loads((SCRIPTS.parent / "Resources/Plugins/index.json").read_bytes())
        system, arch = run_evidence.host()
        smoke = {"status": "ok", "protocol": 2, "abi": 2, "api_version": "0.0.2", "engine": "pulley64",
                 "os": system, "arch": "aarch64" if arch == "arm64" else arch, "debug": True,
                 "plugins": [{"plugin": row["id"], "content_sha256": row["content_sha256"], "wasm_bytes": 100,
                              "compile_ms": 1.0, "cache_hit_ms": 0.0, "instantiate_ms": 0.1, "callback_ms": 0.2}
                             for row in index["packages"]]}

        def execute(label, command, cwd, env):
            log = output("tests::guest_contracts::case" if label == "lib" else "other")
            return label, command, subprocess.CompletedProcess(command, 0, log)

        def invoke(command, **kwargs):
            if command[-1] == "--check-plugin-runtime":
                self.assertEqual(command[0], str(executable))
                self.assertFalse((root / "target/v2-ci/ignored-tests.json").exists())
                return subprocess.CompletedProcess(command, 0, json.dumps(smoke))
            self.assertIn("--verify-embedded", command)
            return subprocess.CompletedProcess(command, 0)

        with (patch.dict(os.environ, env, clear=True), patch.object(ci, "ROOT", root),
              patch.object(run_evidence, "source_state", return_value=("a" * 40, False)),
              patch.object(ci, "resolve_workspace_test_executables", return_value=bins),
              patch.object(ci, "list_ignored", return_value=inventory),
              patch.object(ci, "_run_buffered_command", side_effect=execute),
              patch.object(ci, "check_archives") as archives,
              patch.object(ci, "subprocess") as processes, contextlib.redirect_stdout(io.StringIO())):
            processes.run.side_effect = invoke
            ci.main([])
            archives.assert_called_once()
            self.assertEqual(archives.call_args.args[:3],
                             (executable, root.resolve() / "bundle/examples", root.resolve() / "official"))
            directory = root / "target/v2-ci"
            jit, receipt = run_evidence.load_evidence(directory / "jit-smoke.json", "jit-smoke")
            audit, cases = run_evidence.load_evidence(directory / "ignored-tests.json", "ignored-tests")
            self.assertEqual(receipt, smoke)
            self.assertEqual(jit["executable_sha256"], run_evidence.file_sha256(executable))
            self.assertEqual(jit["started_at"], audit["started_at"])
            self.assertEqual(audit["fixtures"]["harness.iris-plugin-host.lib"],
                             run_evidence.file_sha256(bins["iris-plugin-host", "lib"]))
            self.assertIn("example.demo.irisplugin", audit["fixtures"])
            self.assertIn("manual", cases[0])
            self.assertEqual(cases[1]["suite"], "lib")
            self.assertNotIn(str(root), json.dumps([jit, audit]))

            # A late smoke failure invalidates the inventory from this same invocation.
            smoke["unexpected_path"] = str(root)
            with self.assertRaisesRegex(ValueError, "Unexpected plugin runtime"):
                ci.main([])
            for kind in ("jit-smoke", "ignored-tests"):
                path = directory / f"{kind}.json"
                self.assertFalse(path.exists())
                record, result = run_evidence.load_evidence(path, kind)
                self.assertIsNone(result)
                self.assertEqual(record["status"], "failed")
                self.assertNotIn(str(root), json.dumps(record))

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
        manifest = Path(self.enterContext(tempfile.TemporaryDirectory())) / "Cargo.toml"
        manifest.write_text('[package]\nname="iris-plugin-host"\n', encoding="utf-8")

        def artefact(target, executable, **profile):
            return json.dumps({"reason": "compiler-artifact", "executable": executable,
                               "manifest_path": str(manifest),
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
