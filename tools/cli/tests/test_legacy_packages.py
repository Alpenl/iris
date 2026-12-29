"""Offline M3-2d controls. No downloaded package or credentials required."""
from hashlib import sha256
import json
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import legacy_packages as check
else:
    import legacy_packages as check


class CacheCases(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix="private-case-")))
        self.entry = dict(id="community.test", min_iris_version="0.0.63", api_version="0.0.9",
                          permissions_hint=["read_state"])
        self.manifest = dict(id="community.test", name="Test", version="0.0.1", protocol=2,
                             abi=2, api_version="0.0.9", permissions=["read_state"],
                             entry=None, preset={"name": "Review"})
        self.archive = self.root / self.entry["id"] / "community.test-v0.0.1.irisplugin"
        self.archive.parent.mkdir()
        self.sums = self.archive.with_name("SHA256SUMS")
        self.options = check.Options(artifacts=self.root)
        self.pin = self.store(self.manifest)

    def store(self, manifest, extra=None):
        data = check.packed({"plugin.json": check.plugin.canonical_manifest_bytes(manifest)} | (extra or {}))
        self.archive.write_bytes(data)
        digest = sha256(data).hexdigest()
        self.sums.write_text(f"{digest}  {self.archive.name}\n", encoding="ascii")
        return dict(tag="v0.0.1", size=len(data), sha256=digest,
                    sums_sha256=sha256(self.sums.read_bytes()).hexdigest())

    def review(self, **changes):
        result = check.review("", "community", self.entry, changes.get("options", self.options),
                              pin=changes.get("pin", self.pin))
        self.assertNotIn(str(self.root), json.dumps(result))
        self.assertNotIn("private-case-", json.dumps(result))
        self.assertFalse(result["installed"])
        return result

    def test_byte_substitution_cannot_be_hidden_by_a_new_local_checksum(self):
        self.assertEqual(self.review()["status"], "checked")
        original = self.sums.read_bytes()
        self.store(self.manifest | {"name": "private-case-changed"})
        self.assertEqual(self.review()["status"], "failed")
        self.sums.write_bytes(original)
        self.assertEqual(self.review()["status"], "failed")
        self.sums.unlink()
        self.assertEqual(self.review()["status"], "missing")
        self.store(self.manifest)
        self.archive.unlink()
        self.assertEqual(self.review()["status"], "missing")

    def test_verified_release_bytes_still_require_matching_scope_and_a_safe_archive(self):
        for changes in [{"permissions": []}, {"dependencies": [{}]}, {"id": "community.other"},
                        {"version": "0.0.2"}, {"api_version": "0.0.3"}]:
            with self.subTest(changes=changes):
                pin = self.store(self.manifest | changes)
                self.assertEqual(self.review(pin=pin)["status"], "failed")
        for path in ("../escape", "Plugin.JSON"):
            with self.subTest(path=path):
                bad = self.store(self.manifest, {path: b"not an asset"})
                item = self.review(pin=bad)
                self.assertEqual((item["status"], item["reason"]), ("failed", "archive_contents"))
        stray = self.store(self.manifest, {"plugin.wasm": check.plugin.WASM_MAGIC})
        self.assertEqual(self.review(pin=stray)["reason"], "manifest_or_entry")
        self.entry["id"] = "iris.guides"
        self.archive = self.root / "iris.guides" / "iris.guides-v0.0.1.irisplugin"
        self.archive.parent.mkdir()
        self.sums = self.archive.with_name("SHA256SUMS")
        official = self.store(self.manifest | {"id": "iris.guides"})
        # Changing a name in untrusted input cannot turn it into a bundled record.
        issue = self.review(pin=official)
        self.assertEqual((issue["status"], issue["reason"]), ("failed", "manifest_or_entry"))

    def test_partial_results_preserve_the_minimum_host_failure(self):
        options = check.Options(artifacts=self.root, host_version="0.0.62")
        too_old = self.review(options=options)
        self.assertEqual((too_old["status"], too_old["reason"]), ("failed", "host_too_old"))
        self.assertTrue(too_old["archive_checked"])
        current = check.Options(artifacts=self.root, host_version="0.0.63")
        self.assertEqual(self.review(options=current)["status"], "checked")

    def test_published_wire_order_is_separate_from_host_and_package_versions(self):
        for api in ("0.0.3", "0.1.0", "0.1.8", "0.0.9", "0.0.8", "0.0.10", "0.1.9", "0.0.09"):
            with self.subTest(api=api):
                self.entry["api_version"] = api
                row = self.review(pin=self.store(self.manifest | {"api_version": api}))
                self.assertEqual(row["status"] == "checked", api in {"0.0.3", "0.1.0", "0.1.8", "0.0.9"})
                if api == "0.0.10":
                    self.assertTrue(check.plugin.compatible_api(api))
                    self.assertEqual(row["reason"], "frozen_api_incompatible")
                    self.assertFalse(row["archive_checked"])
                self.assertEqual(row["version"], "0.0.1")
                self.assertEqual(row["min_iris_version"], "0.0.63")

    def test_command_id_references_and_limits_are_checked_before_any_sdk_call(self):
        command = {"id": "open", "title": "Open"}
        valid = self.manifest | {"commands": [command], "settings_command_id": "open"}
        row = self.review(pin=self.store(valid))
        self.assertEqual((row["command_ids"], row["permissions"]), (["open"], ["read_state"]))
        for change in [{"commands": [command] * 2}, {"commands": []}, {"settings_command_id": "missing"},
                       {"source_provider": {"label": "Source", "add_command_id": "unknown"}},
                       {"commands": [command | {"title": "\u202e"}]},
                       {"commands": [command | {"context_menu": 1}]},
                       {"commands": [dict(id=f"c{i}", title="Item", context_menu=True) for i in range(17)],
                        "settings_command_id": "c0"}]:
            with self.subTest(change=change):
                item = self.review(pin=self.store(valid | change))
                self.assertEqual((item["status"], item["reason"]), ("failed", "command_declarations"))
                self.assertNotIn("command_ids", item)

    def test_header_only_truncated_and_incompatible_wasm_fail_even_when_pinned(self):
        wasm = runpy.run_path(str(check.SCRIPTS / "tests/subtitle_fixtures.py"))["build_local_only_translator_wasm"]()
        manifest = self.manifest | {"entry": "plugin.wasm"}
        accepted = self.review(pin=self.store(manifest, {"plugin.wasm": wasm}))
        self.assertEqual(accepted["status"], "checked")
        self.assertEqual(accepted["wasm_sha256"], sha256(wasm).hexdigest())
        for bad in (check.plugin.WASM_MAGIC, wasm[:-1], wasm + b"\x07\x01\x00", wasm + b"\x00\xff\xff\xff\xff\x10",
                    wasm.replace(b"iris_alloc", b"iris_other"), wasm.replace(b"memory\x02", b"memory\x00")):
            item = self.review(pin=self.store(manifest, {"plugin.wasm": bad}))
            self.assertEqual((item["status"], item["reason"]), ("failed", "wasm_exports"))
            self.assertFalse(item["archive_checked"])

    def test_optional_pair_checks_version_and_receiving_contract_without_granting_access(self):
        contract = {"id": "notes.append", "version": 1}
        consumer = dict(status="checked", id="example.a", version="0.0.1", permissions=["read_state"],
                        optional_dependencies=[dict(id="example.b", min_version="0.0.2", contract=contract)])
        provider = dict(status="checked", id="example.b", version="0.0.10", delivery_contracts=[contract])
        for change, version_ok, contract_ok in (({}, True, True), ({"version": "0.0.1"}, False, True),
                                                ({"delivery_contracts": [contract | {"version": 2}]}, True, False)):
            pair = check.combination(consumer, provider | change)
            link, = pair["optional_links"]
            self.assertEqual((link["version_satisfied"], link["contract_satisfied"]), (version_ok, contract_ok))
            self.assertFalse(pair["interaction_tested"])
            self.assertEqual(consumer["permissions"], ["read_state"])

    def test_redirected_inputs_are_rejected_without_reading_the_target(self):
        moved = self.root / "unrelated"
        self.archive.rename(moved)
        try:
            self.archive.symlink_to(moved)
        except OSError as exc:
            self.skipTest(f"local links unavailable: {exc.strerror}")
        with patch.object(check.legacy, "verify_package", side_effect=AssertionError) as validator:
            self.assertEqual(self.review()["status"], "failed")
            validator.assert_not_called()

    def test_independent_wasm_checksum_list_rejects_shrinkage_and_replacement(self):
        name = "example.sample.irisplugin"
        sums = self.root / "SHA256SUMS"
        line = f"{'a' * 64}  {name}\n"
        sums.write_bytes(line.encode())
        pinned = check.Options(wasm_examples=self.root, wasm_lock_sha256=sha256(sums.read_bytes()).hexdigest())
        self.assertEqual(check.locked_examples(pinned, {name}), {name: "a" * 64})
        for replaced in ("", line * 2, line.replace(name, "../unrelated"), line.replace("a", "f")):
            sums.write_bytes(replaced.encode())
            with self.assertRaises(ValueError):
                check.locked_examples(pinned, {name})
        for malformed in (line * 2, line.replace(name, "../unrelated")):
            sums.write_bytes(malformed.encode())
            changed = check.Options(wasm_examples=self.root, wasm_lock_sha256=sha256(sums.read_bytes()).hexdigest())
            with self.assertRaises(ValueError):
                check.locked_examples(changed, {name})

    def test_sdk_output_requires_the_selected_identity_permissions_and_api(self):
        binary = self.root / "validate-manifest"
        binary.write_bytes(b"never executed")
        stage = self.root / "stage"
        stage.mkdir()
        identity = {k: self.manifest[k] for k in ("id", "version", "entry", "permissions")}
        expected = dict(ok=True, plugin=identity, api_version=check.plugin.PLUGIN_API_VERSION,
                        derived_scope=None)
        digest = check.file_sha256(binary)

        def response(command, **kwargs):
            self.assertEqual(command, [binary, "--dir", stage])
            self.assertNotIn("PATH", kwargs["env"])
            self.assertLessEqual(kwargs["timeout"], 20)
            kwargs["stdout"].write(raw)
            return subprocess.CompletedProcess(command, 0)

        with patch.object(subprocess, "run", side_effect=response):
            raw = json.dumps(expected).encode()
            check.validate_sdk(binary, stage, self.manifest, False, digest)
            for change in ({"ok": 1}, {"api_version": "0.0.3"}, {"plugin": identity | {"id": "other"}},
                           {"plugin": identity | {"permissions": []}}, {"diagnostics": [{}]}):
                raw = json.dumps(expected | change).encode()
                with self.assertRaises(ValueError):
                    check.validate_sdk(binary, stage, self.manifest, False, digest)
            raw = b'{"ok":true,"ok":false}'
            with self.assertRaises(ValueError):
                check.validate_sdk(binary, stage, self.manifest, False, digest)
            binary.write_bytes(b"replacement")
            with self.assertRaises(ValueError):
                check.validate_sdk(binary, stage, self.manifest, False, digest)


class FrozenGitCases(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        base, _ = check.legacy.inputs()
        if (not (check.ROOT / ".git").exists()
                or check.legacy.git(check.ROOT, "cat-file", "-t", base["source"], optional=True) != b"commit\n"):
            raise unittest.SkipTest("Frozen Git commit unavailable. The regression command itself fails closed.")
        cls.source, cls.pins, cls.snapshot, cls.entries = check.inventory()

    def test_every_record_survives_absent_caches_and_the_batch_is_incomplete(self):
        with patch.object(check, "inventory", return_value=(self.source, self.pins, self.snapshot, self.entries)):
            result = check.run(check.Options())
        self.assertEqual((result["expected"], result["checked"], result["missing"], result["failed"]),
                         (29, 12, 17, 0))
        self.assertEqual(result["frozen_api_version"], "0.0.9")
        self.assertEqual(result["sdk_api_version"], check.plugin.PLUGIN_API_VERSION)
        self.assertFalse(result["ok"] or result["acceptance"] or result["runtime_tested"])
        examples = [item for item in result["packages"] if item["group"] == "example"]
        self.assertEqual(len(examples), 21)
        self.assertTrue(all(item["declaration_checked"] for item in examples))
        self.assertEqual(sum(item["reason"] == "wasm_example_lock" for item in examples), 11)
        self.assertEqual(len(result["combinations"]), 4)
        self.assertFalse(any(item["inputs_checked"] or item["interaction_tested"]
                             for item in result["combinations"]))

    def test_missing_validator_does_not_invoke_a_build_or_hide_available_archives(self):
        records = self.source, self.pins, self.snapshot, self.entries
        with tempfile.TemporaryDirectory() as tmp, patch.object(check, "inventory", return_value=records):
            with patch.object(check, "validate_sdk") as validator:
                result = check.run(check.Options(validator=Path(tmp) / "validate-manifest"))
                validator.assert_not_called()
        self.assertEqual((result["archives_checked"], result["failed"], result["missing"]), (12, 12, 17))
        self.assertTrue(all(not r["archive_checked"] or r["sdk"] == "unavailable"
                            for r in result["packages"]))
        self.assertFalse(result["ok"])

    def test_changed_worktree_release_pins_are_rejected_before_package_reads(self):
        original = check.frozen

        def modified(commit, name):
            raw = original(commit, name)
            if name == "scripts/fixtures/iris-legacy-release.json":
                data = json.loads(raw)
                next(iter(data["community"].values()))["sha256"] = "0" * 64
                return json.dumps(data).encode()
            return raw

        with patch.object(check, "frozen", side_effect=modified), patch.object(check.legacy, "snapshot") as snapshot:
            with self.assertRaisesRegex(ValueError, "unreviewed"):
                check.inventory()
            snapshot.assert_not_called()

    def test_a_changed_bundled_copy_never_falls_back_to_the_original(self):
        item = self.snapshot["bundled"][0]
        with tempfile.TemporaryDirectory() as tmp:
            options = check.Options(bundled=Path(tmp))
            path = Path(tmp) / item["file"]
            self.assertEqual(check.review(self.source, "bundled", item, options)["status"], "missing")
            raw = check.frozen(self.source, "Resources/Plugins/" + item["file"])
            path.write_bytes(raw)
            result = check.review(self.source, "bundled", item, options)
            self.assertEqual((result["status"], result["sha256"]), ("checked", item["sha256"]))
            path.write_bytes(raw[:-1] + bytes([raw[-1] ^ 1]))
            self.assertEqual(check.review(self.source, "bundled", item, options)["status"], "failed")

    def test_approved_example_digest_does_not_excuse_changed_source_assets(self):
        item = next(r for r in self.snapshot["examples"] if r["kind"] == "wasm")
        parts = check.example_parts(self.source, item)
        # A synthetic header tests structural rejection only. No Wasm is built or run.
        data = check.packed(parts | {"plugin.wasm": check.plugin.WASM_MAGIC, "assets/added": b"extra"})
        with tempfile.TemporaryDirectory() as tmp:
            name = item["id"] + ".irisplugin"
            (Path(tmp) / name).write_bytes(data)
            row = check.review(self.source, "example", item, check.Options(wasm_examples=Path(tmp)),
                               locks={name: sha256(data).hexdigest()})
            self.assertEqual((row["status"], row["reason"]), ("failed", "frozen_example_contents"))


if __name__ == "__main__":
    unittest.main()
