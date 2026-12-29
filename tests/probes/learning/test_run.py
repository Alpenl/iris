"""Synthetic archives and libtest transcripts only. No guest or signing runs."""
import contextlib
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch
from zipfile import ZipFile

import replay
from test_windows import ObservationTests, SessionTests


HOST = "install_learning_fixture"
DESKTOP = "ui::plugins::offline::installation::tests::learning::offline_signed_learning_panel"


def report(name):
    return (f"running 1 test\r\ntest {name} ... ok\r\n"
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; "
            "4 filtered out; finished in 0.03s\r\n")


class ReplayTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.inputs = {}
        for name in ("notebook", "highlights"):
            path = self.root / f"样本 {name}.irisplugin"
            wasm = b"\0asm\x01\0\0\0" + name.encode()
            with ZipFile(path, "w") as archive:
                archive.writestr("plugin.json", json.dumps({
                    "id": "studio." + name, "version": "0.0.1", "entry": "plugin.wasm",
                }))
                archive.writestr("plugin.wasm", wasm)
            self.inputs[f"{name}-package"] = str(path)
            self.inputs[f"{name}-sha256"] = sha256(path.read_bytes()).hexdigest()
            self.inputs[f"{name}-wasm-sha256"] = sha256(wasm).hexdigest()
        self.bins = {f"{name}-test": str(self.root / f"{name}.exe") for name in ("host", "desktop")}
        for path in self.bins.values():
            Path(path).touch()
        self.options = self.inputs | self.bins
        self.calls = self.enterContext(patch.object(replay.subprocess, "run", side_effect=self.harness))
        self.output = self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        self.errors = self.enterContext(contextlib.redirect_stderr(io.StringIO()))

    def harness(self, command, *, cwd, env, **options):
        name = command[command.index("--exact") + 1]
        plugin = env["IRIS_LEARNING_ID"]
        folder = Path(env["IRIS_LEARNING_FIXTURE_DIR"])
        self.assertEqual(folder.parent, cwd)
        self.assertEqual(Path(env["HOME"]), cwd)
        self.assertEqual(Path(env["TEMP"]), cwd)
        self.assertEqual(Path(env["TMPDIR"]), cwd)
        self.assertNotIn("IRIS_CONTROL", env)
        self.assertIn("--ignored", command)
        self.assertIn("--test-threads=1", command)
        self.assertGreater(options["timeout"], 0)
        package = folder / "release" / f"{plugin}-v0.0.1.irisplugin"
        panel = plugin.removeprefix("studio.")
        self.assertEqual(env["IRIS_LEARNING_SHA256"], self.inputs[f"{panel}-sha256"])
        if name == HOST:
            self.assertEqual(command[0], self.bins["host-test"])
            self.assertEqual(list(folder.iterdir()), [])
            if os.name != "nt":
                self.assertEqual(folder.stat().st_mode & 0o777, 0o700)
            self.assertEqual(env["IRIS_LEARNING_PACKAGE"], self.inputs[f"{panel}-package"])
            self.assertEqual(env["IRIS_LEARNING_WASM_SHA256"], self.inputs[f"{panel}-wasm-sha256"])
            package.parent.mkdir()
            package.write_bytes(Path(env["IRIS_LEARNING_PACKAGE"]).read_bytes())
        else:
            self.assertEqual(command[0], self.bins["desktop-test"])
            self.assertEqual(name, DESKTOP)
            self.assertNotIn("IRIS_LEARNING_PACKAGE", env)
            self.assertEqual(package.read_bytes(), Path(self.inputs[f"{panel}-package"]).read_bytes())
        return subprocess.CompletedProcess(command, 0, report(name))

    def invoke(self, options, *flags):
        args = [item for key, value in options.items() for item in (f"--{key}", value)]
        replay.main([*args, *flags])

    def reject(self, options, *flags, status=1):
        with self.assertRaises(SystemExit) as exit_code:
            self.invoke(options, *flags)
        self.assertEqual(exit_code.exception.code, status)
        self.assertEqual(self.output.getvalue(), "")
        self.assertNotIn(str(self.root), self.errors.getvalue())

    def test_preflight_never_executes(self):
        self.invoke(self.inputs, "--inputs-only")
        self.calls.assert_not_called()
        summary = json.loads(self.output.getvalue())
        self.assertFalse(summary["runtime_executed"])
        self.assertEqual(summary["tests_passed"], 0)

    def test_checks_both_pairs_before_running(self):
        self.reject(self.inputs, status=2)
        self.reject(self.options, "--inputs-only", status=2)
        self.reject(self.options | {"desktop-test": self.bins["host-test"]})
        for option in self.options:
            self.reject({k: v for k, v in self.options.items() if k != option}, status=2)
            if option.endswith("sha256"):
                self.reject(self.options | {option: "0" * 64})
        # Both digests agree with the supplied file, but it belongs to the other panel.
        wrong = {k.replace("notebook", "highlights"): v for k, v in self.inputs.items()
                 if k.startswith("notebook")}
        self.reject(self.options | wrong)
        self.calls.assert_not_called()

    def test_bad_second_archive_never_starts_the_first_fixture(self):
        package = Path(self.inputs["highlights-package"])
        for extra, wasm in [(True, b"\0asm\x01\0\0\0xx"), (False, b"\0asm\x01\0\0\0")]:
            with ZipFile(package, "w") as archive:
                archive.writestr("plugin.json", json.dumps({
                    "id": "studio.highlights", "version": "0.0.1", "entry": "plugin.wasm",
                }))
                archive.writestr("plugin.wasm", wasm)
                if extra:
                    archive.writestr("assets/extra", b"extra")
            self.reject(self.options | {"highlights-sha256": sha256(package.read_bytes()).hexdigest(),
                                        "highlights-wasm-sha256": sha256(wasm).hexdigest()})
        self.calls.assert_not_called()

    def test_privately_replays_the_two_distinct_packages(self):
        with patch.dict(os.environ, {"IRIS_CONTROL": "private", "IRIS_LEARNING_ID": "stale"}):
            self.invoke(self.options)
        calls = self.calls.call_args_list
        self.assertEqual([c.kwargs["env"]["IRIS_LEARNING_ID"] for c in calls],
                         ["studio.notebook"] * 2 + ["studio.highlights"] * 2)
        roots = {c.kwargs["cwd"] for c in calls}
        self.assertEqual(len(roots), 2)
        self.assertFalse(any(root.exists() for root in roots))
        summary = json.loads(self.output.getvalue())
        self.assertEqual(summary["tests_passed"], 4)
        self.assertTrue(summary["runtime_executed"])
        self.assertNotIn(str(self.root), self.output.getvalue())

    def test_incomplete_or_ambiguous_results_never_count(self):
        for stage, name in enumerate((HOST, DESKTOP), start=1):
            good = report(name)
            for code, log in ((0, "running 0 tests\n"), (0, report("other")), (0, good + good),
                              (0, good.replace("0 ignored", "1 ignored")), (101, good),
                              (0, good.replace("... ok", f"... ok\ntest {name} ... ok")),
                              (0, f"test {name} ... ok\n" + good)):
                def replace(*args, **kwargs):
                    # Still create the handoff, so a missing file cannot mask a parser bug.
                    result = self.harness(*args, **kwargs)
                    if self.calls.call_count == stage:
                        return subprocess.CompletedProcess([], code, log, str(self.root))
                    return result

                self.calls.reset_mock()
                self.calls.side_effect = replace
                self.reject(self.options)
                self.assertEqual(self.calls.call_count, stage)
                self.assertFalse(self.calls.call_args.kwargs["cwd"].exists())

    def test_timeout_stops_and_discards_the_fixture(self):
        self.calls.side_effect = subprocess.TimeoutExpired(str(self.root), 180)
        self.reject(self.options)
        self.calls.assert_called_once()
        self.assertFalse(self.calls.call_args.kwargs["cwd"].exists())

    def test_changed_handoff_or_original_stops_before_the_next_test(self):
        for index, original in ((1, False), (2, False), (4, False), (1, True)):
            def replace(*args, **kwargs):
                result = self.harness(*args, **kwargs)
                if self.calls.call_count == index:
                    output = Path(kwargs["env"]["IRIS_LEARNING_FIXTURE_DIR"])
                    path = Path(self.inputs["notebook-package"]) if original else next((output / "release").iterdir())
                    path.write_bytes(b"changed")
                return result

            self.calls.reset_mock()
            self.calls.side_effect = replace
            self.reject(self.options)
            self.assertEqual(self.calls.call_count, index)
            self.assertFalse(self.calls.call_args.kwargs["cwd"].exists())


if __name__ == "__main__":
    unittest.main()
