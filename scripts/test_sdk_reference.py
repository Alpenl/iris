"""Offline, mutation-based checks for the reviewed SDK reference."""
import hashlib
import json
from pathlib import Path
import runpy
import shutil
import tempfile
import tomllib
import unittest

if not __package__:
    import sys
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from tools.cli import sdk_reference as sdk


class ReferenceTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        for relative in sdk.SOURCES:
            dest = self.root / relative
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(sdk.ROOT / relative, dest)
        self.snapshot = self.root / sdk.FIXTURES
        shutil.copytree(sdk.ROOT / sdk.FIXTURES, self.snapshot)

    def reject(self, path, old, new, *, field=None):
        data = path.read_bytes()
        self.assertIn(old.encode(), data)
        try:
            path.write_bytes(data.replace(old.encode(), new.encode(), 1))
            with self.assertRaises(sdk.Drift) as caught:
                sdk.verify(self.root, self.snapshot)
            issue = caught.exception.issue
            self.assertEqual(issue["code"], "IRIS-PLUGIN-003")
            if field:
                self.assertEqual(issue["field"], field)
        finally:
            path.write_bytes(data)

    def test_read_only_reproduction_and_independent_locked_consumer(self):
        before = {file: file.read_bytes() for file in self.snapshot.rglob("*") if file.is_file()}
        artifacts = sdk.verify(self.root, self.snapshot)
        self.assertEqual(before, {file: file.read_bytes() for file in before})
        other = self.root / "reference"
        sdk.export(other, artifacts)
        self.assertEqual(sdk.verify(self.root, other), artifacts)
        with self.assertRaises(FileExistsError):
            sdk.export(other, artifacts)
        build = self.root / "consumer"
        sdk.export(build, artifacts, consumer=True)
        lock = tomllib.loads((build / "Cargo.lock").read_text(encoding="utf-8"))["package"]
        local = {p["name"]: p["version"] for p in lock if not p.get("source")}
        self.assertEqual(local, {"iris-api": "0.0.10", "iris-plugin-sdk": "0.0.10", "iris-reference-test": "0.0.1"})
        self.assertEqual((build / "src/replay.rs").read_bytes(), artifacts["replay.rs"])
        self.assertEqual((build / "src/0.0.10/viewer_input.json").read_bytes(), artifacts["0.0.10/viewer_input.json"])
        self.assertEqual((build / "vendor/iris-plugin-sdk/src/viewer.rs").read_bytes(),
                         (sdk.ROOT / sdk.SDK / "src/viewer.rs").read_bytes())
        self.assertEqual((build / "vendor/iris-plugin-sdk/src/ui.rs").read_bytes(),
                         (sdk.ROOT / sdk.SDK / "src/ui.rs").read_bytes())
        self.assertFalse((build / "target").exists())

    def test_generated_drift_stale_translations_broken_history_and_injected_exports(self):
        for filename, old, new in [
            ("bindings.rs", "seek_absolute", "internal_debug"),
            ("bindings.d.ts", "seconds: number", "milliseconds: number"),
            ("commands.json", "120.0", "120000.0"),
            ("settled.json", '"window": "2"', '"window": "1"'),
            ("plugin.json", "control_playback", "experimental_preview"),
            ("en.md", "119.75", "120"),
            ("zh-Hans.md", "百分数", "毫秒"),
            ("en.md", "../0.0.3/en.md", "../0.0.4/en.md"),
        ]:
            with self.subTest(filename=filename, text=old):
                self.reject(self.snapshot / "0.0.9" / filename, old, new, field="generated")
        (self.snapshot / "0.0.9" / "internal.rs").write_text("pub use iris_base::*;", encoding="utf-8")
        with self.assertRaises(sdk.Drift) as caught:
            sdk.verify(self.root, self.snapshot)
        self.assertEqual(caught.exception.issue["field"], "public")

    def test_candidate_preserves_every_prior_reference_byte_and_manifest_floor(self):
        self.assertEqual(sdk.CURRENT, "0.0.10")
        for version, expected in (
            ("0.0.3", "cbbc98c9963d9cbb3e6e0a00c16f8b42c967dc8b48c26ca7d72353df5415ae86"),
            ("0.0.9", "2f417cf772a816baef9c1bef0065b425ac8979d6248ebe5a45f1b156d329a1c3"),
        ):
            files = sorted((self.snapshot / version).iterdir())
            raw = b"".join(path.name.encode() + b"\0" + path.read_bytes() for path in files)
            self.assertEqual(hashlib.sha256(raw).hexdigest(), expected)
        artifacts = sdk.verify(self.root, self.snapshot)
        for version in ("0.0.3", "0.0.9", "0.0.10"):
            self.assertEqual(json.loads(artifacts[f"{version}/plugin.json"])["api_version"], version)

    def test_standalone_version_order_keeps_historical_01_and_rejects_unissued_minimums(self):
        tools = runpy.run_path(str(sdk.ROOT / "scripts/iris-plugin.py"))
        accepts = tools["compatible_api"]
        self.assertEqual(tools["PLUGIN_API_VERSION"], "0.0.10")
        for minimum in ("0.0.3", *(f"0.1.{i}" for i in range(9)), "0.0.9", "0.0.10"):
            self.assertTrue(accepts(minimum), minimum)
        for minimum in ("0.0.2", *(f"0.0.{i}" for i in range(4, 9)), "0.1.9", "0.0.11", "0.0.010"):
            self.assertFalse(accepts(minimum), minimum)
        for host in ("0.0.3", "0.1.8", "0.0.9"):
            self.assertFalse(accepts("0.0.10", host))
        self.assertFalse(accepts("0.0.9", "0.1.8"))
        for version in ("0.0.3", "0.0.9", "0.0.10"):
            manifest = json.loads((self.snapshot / version / "plugin.json").read_bytes())
            tools["validate_manifest"](manifest)
            self.assertEqual(manifest["api_version"], version)
        viewer = json.loads((self.snapshot / "0.0.10/plugin.json").read_bytes())
        for change in ({"api_version": "0.0.9"}, {"api_version": "0.1.8"}, {"permissions": []},
                       {"viewer": None}, {"viewer": {"experiment": 2, "magic_hex": "01"}}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                tools["validate_manifest"](viewer | change)

    def test_viewer_reference_keeps_identity_ranges_navigation_and_experimental_scope(self):
        for filename, old, new in (
            ("plugin.json", "read_selected_resource", "read_state"),
            ("bindings.rs", "dispatch", "internal_debug"),
            ("bindings.d.ts", "offset: string", "offset: number"),
            ("bindings.d.ts", "readText(options?", "readText(options"),
            ("en.md", "--sample-file", "--filename"),
            ("zh-Hans.md", "plugin.js", "plugin.ts"),
            ("viewer_input.json", '"window": "2"', '"window": "1"'),
            ("viewer_input.json", '"blob": "21"', '"blob": 21'),
            ("viewer_read.json", '"offset": "6"', '"offset": "7"'),
            ("viewer_display.json", '"request_id": "12"', '"request_id": "11"'),
            ("viewer_display.json", '"locator": "line-2"', '"locator": "line-1"'),
            ("en.md", "Experiment 1", "Stable"),
            ("zh-Hans.md", "4 MiB", "40 MiB"),
        ):
            with self.subTest(sample=filename, token=old):
                self.reject(self.snapshot / "0.0.10" / filename, old, new, field="generated")
        (self.snapshot / "0.0.10" / "internal.rs").touch()
        with self.assertRaises(sdk.Drift) as caught:
            sdk.verify(self.root, self.snapshot)
        self.assertEqual(caught.exception.issue["field"], "public")

    def test_both_viewer_guides_ship_the_real_script_starter(self):
        source = Path("tools/cli/templates/viewer.js")
        starter = (sdk.ROOT / source).read_text(encoding="utf-8")
        for lang in ("en", "zh-Hans"):
            page = (self.snapshot / sdk.CURRENT / f"{lang}.md").read_text(encoding="utf-8")
            self.assertIn(starter, page)
            self.assertIn('iris-cli test --sample-file sample.srt pages.js', page)
            self.assertIn("MockHost", page)
            self.assertIn("424f4f4b23", page)
        self.reject(self.root / source, "16384", "16385", field="generated")

    def test_viewer_source_drift_blocks_generation_even_with_unchanged_artifacts(self):
        for relative, old, new, field in (
            (sdk.VIEWER / "Cargo.lock", 'name = "itoa"', 'name = "other"', "registry"),
            (sdk.SDK / "tests/fixtures/rust/Cargo.lock", 'version = "2.8.4"', 'version = "2.8.5"', "registry"),
            (sdk.VIEWER / "Cargo.lock", 'version = "0.0.10"', 'version = "0.0.9"', "iris-api"),
            (sdk.VIEWER / "Cargo.lock", ' "iris-api",', ' "iris-base",', "iris-plugin-sdk"),
            (sdk.VIEWER / "Cargo.toml", "iris-plugin-sdk =", "iris-base =", "dependencies"),
            (sdk.VIEWER / "plugin.json", "0.0.10", "0.0.9", "api_version"),
            (sdk.VIEWER / "plugin.json", "read_selected_resource", "read_state", "viewer"),
            (sdk.API / "src/version.rs", "(0, 1, 0..=8)", "(0, 1, 0..=9)", "release_order"),
            (sdk.API / "src/integer.rs", "serializer.serialize_str(text)", "serializer.serialize_u64(value)",
             "decimal_wire"),
            (sdk.API / "src/lib.rs", "patch: 10,", "patch: 9,", "viewer_floor"),
            (sdk.API / "src/v2/manifest.rs", "v.supports(crate::VIEWER_API)", "true", "viewer_gate"),
            (sdk.API / "src/v2/wire.rs", "grants.contains(&Capability::ReadSelectedResource)",
             "grants.contains(&Capability::ReadState)", "viewer_permission"),
            (sdk.API / "src/v2/viewer.rs", "VIEWER_MAX_READS: usize = 8", "VIEWER_MAX_READS: usize = 9",
             "viewer_wire"),
            (sdk.SDK / "src/viewer.rs", "request_id: input.request_id", "request_id: input.blob",
             "viewer_dispatch"),
        ):
            with self.subTest(field=field):
                self.reject(self.root / relative, old, new, field=field)

    def test_method_signature_alone_does_not_establish_compatibility(self):
        for relative, old, new, field in [
            (sdk.SDK / "src/ui.rs", "HostCommand::SeekAbsolute { seconds }",
             "HostCommand::SeekAbsolute { seconds: seconds * 1000.0 }", "seek_absolute"),
            (sdk.SDK / "src/ui.rs", "pub fn seek_absolute(",
             "#[deprecated]\n    pub fn seek_absolute(", "seek_absolute"),
            (sdk.API / "src/v2/wire.rs", "=> grants.contains(&Capability::ControlPlayback),",
             "=> grants.contains(&Capability::ReadState),", "seek_absolute"),
            (sdk.API / "src/v2/wire.rs", "after a seek settles", "as soon as queued", "settled"),
            (sdk.SDK / "src/window.rs", "self.entries.entry(window)", "self.entries.entry(Id(1))", "target"),
            (sdk.SDK / "src/ops.rs", "host.close(operation_id);", "drop(operation_id);", "cancel"),
            (sdk.SDK / "src/client.rs", "&& self.has_capability(capability)", "|| true", "optional_method"),
            ("examples/plugins/shared/playback.rs", "Some(*position)", "Some(*position * 1000.0)", "example_position"),
            (sdk.EXAMPLE / "src/lib.rs", "Some(TextAction::Seek { seconds: 12.5 })",
             "Some(TextAction::Seek { seconds: 12500.0 })", "example_seek"),
        ]:
            with self.subTest(reason=field):
                self.reject(self.root / relative, old, new, field=field)

    def test_mismatched_minimum_lock_and_internal_dependencies_are_not_stable(self):
        self.reject(self.snapshot / "0.0.3/plugin.json", "0.0.3", "0.1.0", field="sha256")
        self.reject(self.root / sdk.EXAMPLE / "plugin.json", "0.0.9", "0.0.10", field="api_version")
        self.reject(self.root / sdk.SDK / "tests/fixtures/rust/Cargo.lock",
                    'version = "0.0.10"', 'version = "0.0.3"', field="iris-api")
        self.reject(self.root / sdk.EXAMPLE / "Cargo.toml", "iris-plugin-sdk =", "iris-base =",
                    field="dependencies")
        self.reject(self.root / sdk.SDK / "Cargo.toml", "[dependencies]",
                    '[dependencies]\nbridge = { package = "iris-base", path = "../iris-base" }',
                    field="dependencies")
        self.reject(self.root / "docs/PLUGIN_PLAYBACK.md",
                    "宿主等播放器确认落点后再发送该事件", "宿主在请求排队后发送该事件")

    def test_an_unrelated_native_change_or_unknown_optional_helper_does_not_expand_the_public_list(self):
        original = sdk.generate(self.root)
        other = self.root / "apps/desktop/src/ui.rs"
        other.parent.mkdir(parents=True)
        other.write_text("// native layout changed", encoding="utf-8")
        ui = self.root / sdk.SDK / "src/ui.rs"
        ui.write_text(ui.read_text(encoding="utf-8").replace(
            "pub fn seek_absolute(", "pub fn experimental_preview() {}\n    pub fn seek_absolute("),
            encoding="utf-8")
        self.assertEqual(sdk.verify(self.root, self.snapshot), original)
        (self.snapshot / sdk.LEGACY / "en.md").unlink()
        with self.assertRaises(sdk.Drift) as caught:
            sdk.verify(self.root, self.snapshot)
        self.assertEqual(caught.exception.issue["file"], "0.0.3/en.md")


if __name__ == "__main__":
    unittest.main()
