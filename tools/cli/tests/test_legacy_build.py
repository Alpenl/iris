"""Local fixture controls. Never run Cargo or use binaries from a previous build."""
from hashlib import sha256
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import legacy_build as builder
else:
    import legacy_build as builder

check = builder.check
fixture = runpy.run_path(str(check.SCRIPTS / "tests/subtitle_fixtures.py"))["build_local_only_translator_wasm"]


class ToolchainCases(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.home = self.root / "cache"
        self.bin = self.root / "toolchain/bin"
        for path in (self.bin, self.home):
            path.mkdir(parents=True)
        for name in ("rustc", "cargo"):
            (self.bin / (name + (".exe" if os.name == "nt" else ""))).write_bytes(b"inert")
        self.std = self.bin.parent / "lib/rustlib" / check.TARGET / "lib/libstd-test.rlib"
        self.std.parent.mkdir(parents=True)
        self.std.write_bytes(b"inert")
        (self.root / "Cargo.lock").write_bytes(b"locked")
        self.recipe = dict(toolchain="1.100.0", cargo_lock_sha256=sha256(b"locked").hexdigest())

    def build(self):
        builder.build(self.root, self.bin, self.home, self.recipe)

    @staticmethod
    def response(command, **kwargs):
        name = Path(command[0]).stem
        return subprocess.CompletedProcess(command, 0, f"{name} 1.100.0 (test)".encode())

    def test_build_delegates_to_the_pinned_recipe_with_offline_and_fresh_targets(self):
        poison = dict(CARGO_TARGET_DIR="old", CARGO_NET_OFFLINE="false", RUSTFLAGS="old",
                      RUSTC_WRAPPER="old", CARGO_REGISTRY_TOKEN="private", CARGO_BUILD_TARGET="other")
        with patch.dict(os.environ, poison), patch.object(subprocess, "run", side_effect=self.response) as process:
            self.build()
        self.assertEqual(process.call_count, 3)
        cmd = process.call_args.args[0]
        self.assertEqual(cmd, [sys.executable, "-I", "-B", str(self.root / check.BUILDER),
                               "--output", str(self.root / "packed")])
        for call in process.call_args_list:
            env = call.kwargs["env"]
            self.assertEqual(env["CARGO_NET_OFFLINE"], "true")
            self.assertEqual(env["CARGO_TARGET_DIR"], str(self.root / "target"))
            self.assertEqual(env["PATH"].split(os.pathsep)[0], str(self.bin))
            self.assertEqual(env["RUSTUP_AUTO_INSTALL"], "0")
            self.assertFalse({"RUSTFLAGS", "RUSTC_WRAPPER", "CARGO_REGISTRY_TOKEN", "CARGO_BUILD_TARGET"} & env.keys())

    def test_missing_target_wrong_version_and_changed_lock_have_no_fallback(self):
        with patch.object(subprocess, "run") as process:
            self.std.unlink()
            with self.assertRaisesRegex(ValueError, "preinstalled"):
                self.build()
            process.assert_not_called()
            self.std.write_bytes(b"inert")
            process.return_value = subprocess.CompletedProcess([], 0, b"rustc 1.99.0")
            with self.assertRaisesRegex(ValueError, "version"):
                self.build()
            process.assert_called_once()
            process.side_effect = self.response
            (self.root / "Cargo.lock").write_bytes(b"new")
            with self.assertRaisesRegex(ValueError, "changed"):
                self.build()


class FrozenBuildCases(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        base, _ = check.legacy.inputs()
        if (not (check.ROOT / ".git").exists()
                or check.legacy.git(check.ROOT, "cat-file", "-t", base["source"], optional=True) != b"commit\n"):
            raise unittest.SkipTest("Frozen Git commit unavailable. The builder itself fails closed.")
        cls.inputs = check.inventory()
        cls.source, _, cls.snapshot, _ = cls.inputs
        cls.recipe = check.candidate_recipe(cls.source, cls.snapshot)
        cls.staged = Path(cls.enterClassContext(tempfile.TemporaryDirectory())).resolve()
        builder.materialize(cls.staged, cls.recipe)

    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="private-build-"))).resolve()
        self.out = self.root / "output"
        self.enterContext(patch.object(check, "inventory", return_value=self.inputs))

        def copy_frozen(root, recipe):
            self.assertEqual(recipe, self.recipe)
            shutil.copytree(self.staged, root, dirs_exist_ok=True)

        self.enterContext(patch.object(builder, "materialize", side_effect=copy_frozen))

    def test_plan_needs_no_cargo_and_preserves_the_independent_example_expectations(self):
        with patch.object(builder, "build") as build:
            result = builder.run(None, None, None)
            build.assert_not_called()
        self.assertEqual((result["ok"], result["planned"], result["built"]), (True, 11, 0))
        self.assertFalse(result["acceptance"] or result["shipped_binary"] or result["runtime_tested"])
        self.assertEqual(self.recipe["cargo_lock_sha256"],
                         "eafba1e3b181eef28f80895d22a2457a70bcd82f59a7df111058b3d9a20e3cf9")
        self.assertEqual(self.recipe["toolchain"], "1.100.0")
        self.assertEqual(self.recipe["crates"]["iris-plugin-sdk"]["version"], "0.0.9")
        rows = {row["id"]: row for row in result["packages"]}
        self.assertEqual(set(rows), {"example." + name for name in (
            "amber-dial-marks", "content-reader", "minutes", "notebook", "notes", "study",
            "subtitle-translator", "text-preview", "video-discussion", "virtual-audio", "watch-stats")})
        self.assertTrue(all(row["api_version"] == "0.0.9" for row in rows.values()))
        self.assertEqual(rows["example.subtitle-translator"]["permissions"], ["subtitle_translate"])
        watch = rows["example.watch-stats"]
        self.assertEqual((watch["version"], watch["settings_command_id"]), ("0.0.2", "open_settings"))
        self.assertEqual(watch["command_ids"], ["reset", "toggle_hud", "toggle_subs", "copy_summary", "open_settings"])

    def test_member_lock_sdk_and_declaration_drift_are_rejected(self):
        root = self.root / "source"
        shutil.copytree(self.staged, root)
        for path, old, new in (("Cargo.lock", "iris-example-study", "other-study"),
                               ("Cargo.toml", "examples/plugins/notes", "other/notes"),
                               ("examples/plugins/study/Cargo.toml", "../../../crates/", "../../../other/"),
                               ("examples/plugins/watch-stats/plugin.json", "toggle_hud", "replacement"),
                               ("examples/plugins/minutes/plugin.json", "read_state", "control_playback"),
                               ("crates/iris-plugin-sdk/Cargo.toml", "0.0.9", "0.0.10")):
            with self.subTest(path=path):
                original = (root / path).read_bytes()
                self.assertIn(old.encode(), original)
                (root / path).write_bytes(original.replace(old.encode(), new.encode()))
                with self.assertRaises(ValueError):
                    builder.plan(root, self.recipe, self.snapshot["examples"])
                (root / path).write_bytes(original)
        with self.assertRaises(ValueError):
            check.candidate_recipe("HEAD", self.snapshot)

    @staticmethod
    def synthetic_outputs(root, _toolchain, _home, recipe):
        # The pure-Python translator makes distinct ABI fixtures, never historical binaries.
        target = root / "target" / check.TARGET / "release"
        target.mkdir(parents=True)
        for key in recipe["examples"]:
            crate = ("iris-example-" + key.removeprefix("example.")).replace("-", "_")
            (target / (crate + ".wasm")).write_bytes(fixture(key))
        # Exercise the unchanged packaging half of the actual frozen builder, with no tool search path.
        env = {"PATH": "", "CARGO_TARGET_DIR": str(root / "target")}
        if os.name == "nt":
            env["SystemRoot"] = os.environ["SystemRoot"]
        subprocess.run([sys.executable, "-I", "-B", str(root / check.BUILDER), "--no-build",
                        "--output", str(root / "packed")], cwd=root, env=env, check=True, capture_output=True)

    def test_two_independent_fixture_packaging_runs_match_and_are_marked_as_local(self):
        second = self.root / "repeat"
        with patch.object(builder, "build", side_effect=self.synthetic_outputs):
            first = builder.run(self.out, None, None)
            repeat = builder.run(second, None, None)
        self.assertTrue(first["ok"] and repeat["ok"], first["reason"])
        self.assertEqual((first["built"], first["wasm_lock_sha256"]), (11, repeat["wasm_lock_sha256"]))
        self.assertEqual({p.name: p.read_bytes() for p in self.out.iterdir()},
                         {p.name: p.read_bytes() for p in second.iterdir()})
        self.assertEqual(len(list(self.out.glob("*.irisplugin"))), 11)
        self.assertNotIn(str(self.root), json.dumps(first))
        options = check.Options(wasm_examples=self.out, wasm_lock_sha256=first["wasm_lock_sha256"])
        report = check.run(options)
        self.assertEqual((report["checked"], report["missing"], report["local_example_rebuilds"]), (23, 6, 11))
        self.assertFalse(report["ok"] or report["runtime_tested"] or report["acceptance"])
        self.assertFalse(report["authorizations_granted"] or report["commands_executed"])
        self.assertTrue(all(p["inputs_checked"] and not p["interaction_tested"] for p in report["combinations"]))
        rebuilt = [row for row in report["packages"] if row["origin"] == "local_example_rebuild"]
        self.assertEqual(len(rebuilt), 11)
        self.assertFalse(any(r["shipped_binary"] or r["installed"] for r in rebuilt))

        names = {key + ".irisplugin" for key in self.recipe["examples"]}
        victim = self.out / "example.minutes.irisplugin"
        victim.write_bytes((self.out / "example.study.irisplugin").read_bytes())
        report = check.run(options)
        self.assertEqual((report["failed"], report["local_example_rebuilds"]), (1, 10))
        self.assertEqual(sum(p["inputs_checked"] for p in report["combinations"]), 3)
        victim.unlink()
        with self.assertRaises(ValueError):
            check.locked_examples(options, names, self.source, self.snapshot)

        # Preserve a correct manifest and reissue the local checksums around a reused module.
        record = next(r for r in self.snapshot["examples"] if r["id"] == "example.minutes")
        parts = check.example_parts(self.source, record)
        victim.write_bytes(check.packed(parts | {"plugin.wasm": fixture("example.study")}))
        sums = "".join(f"{check.file_sha256(p)}  {p.name}\n" for p in sorted(self.out.iterdir())
                       if p.name != "SHA256SUMS").encode()
        (self.out / "SHA256SUMS").write_bytes(sums)
        report = check.run(check.Options(wasm_examples=self.out, wasm_lock_sha256=sha256(sums).hexdigest()))
        self.assertEqual({row["id"] for row in report["packages"] if row["reason"] == "duplicate_example_module"},
                         {"example.minutes", "example.study"})

        # Even a new lock cannot turn an altered recipe into an independently verified historical package.
        (second / check.BUILD).write_text(json.dumps(self.recipe | {"shipped_binary": True}), encoding="ascii")
        sums = "".join(f"{check.file_sha256(p)}  {p.name}\n" for p in sorted(second.iterdir())
                       if p.name != "SHA256SUMS").encode()
        (second / "SHA256SUMS").write_bytes(sums)
        forged = check.Options(wasm_examples=second, wasm_lock_sha256=sha256(sums).hexdigest())
        with self.assertRaisesRegex(ValueError, "recipe"):
            check.locked_examples(forged, names, self.source, self.snapshot)

    def test_incomplete_or_replaced_target_and_build_failure_publish_nothing(self):
        def broken(root, *args):
            self.synthetic_outputs(root, *args)
            file = next((root / "target" / check.TARGET / "release").glob("*.wasm"))
            file.write_bytes(fixture("changed"))

        for failure in (broken, subprocess.CalledProcessError(1, [sys.executable, "private-build-command"])):
            with patch.object(builder, "build", side_effect=failure):
                result = builder.run(self.out, None, None)
            self.assertFalse(result["ok"] or self.out.exists())
            self.assertNotIn("private-build-", json.dumps(result))
            self.assertEqual(list(self.root.iterdir()), [])
        self.out.mkdir()
        existing = self.out / "SHA256SUMS"
        existing.write_bytes(b"existing release bytes")
        with patch.object(builder, "build") as build:
            self.assertFalse(builder.run(self.out, None, None)["ok"])
            build.assert_not_called()
        self.assertEqual(existing.read_bytes(), b"existing release bytes")


if __name__ == "__main__":
    unittest.main()
