"""Offline release checks, without installing or executing community packages."""
from contextlib import redirect_stdout
from hashlib import sha256
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import legacy_snapshot
from release import community_plugins as community


class CommunityReleaseTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.registry = self.root / "registry.json"
        self.enterContext(patch.object(community, "BASELINE", self.registry))
        self.enterContext(patch.object(sys, "argv", ["community_plugins.py", "iris", "0.0.67"]))
        self.fetch = self.enterContext(patch.object(community, "fetch"))

    def test_two_matching_directories_cannot_drop_a_promised_package(self):
        _, pins = legacy_snapshot.inputs()
        entries = [{"id": pid} for pid in pins["community"]]
        extra = {"id": "community.new"}
        with patch.object(community, "check_entry") as check:
            for staged in (entries[:-1], [*entries[:-1], extra], [*entries[:-1], {"id": entries[-1]["id"].upper()}]):
                raw = json.dumps({"schema_version": 2, "entries": staged}).encode()
                self.registry.write_bytes(raw)
                self.fetch.return_value = raw
                with self.subTest(staged=staged[-1]), self.assertRaisesRegex(ValueError, entries[-1]["id"]):
                    community.main()
            check.assert_not_called()
            raw = json.dumps({"schema_version": 2, "entries": [*entries, extra]}).encode()
            self.registry.write_bytes(raw)
            self.fetch.return_value = raw
            community.main()
            self.assertEqual([call.args[0] for call in check.call_args_list], [*entries, extra])

    def test_duplicate_live_fields_cannot_hide_a_different_inventory(self):
        entries = [{"id": pid} for pid in legacy_snapshot.inputs()[1]["community"]]
        raw = json.dumps({"schema_version": 2, "entries": entries}).encode()
        self.registry.write_bytes(raw)
        self.fetch.return_value = b'{"entries":[],' + raw[1:]
        with patch.object(community, "check_entry") as check, self.assertRaisesRegex(ValueError, "duplicate"):
            community.main()
        check.assert_not_called()

    def test_dependency_contract_versions_require_the_same_json_type(self):
        def registry(version):
            dependency = {"id": "community.source", "contract": {"id": "feed", "version": version}}
            return {"schema_version": 2, "entries": [{"id": "community.demo", "dependencies": [dependency]}]}

        self.assertEqual(community.verified_entries(registry(1), registry(1)), registry(1)["entries"])
        for wrong in (True, 1.0):
            with self.subTest(wrong=wrong), self.assertRaisesRegex(ValueError, "Candidate entries"):
                community.verified_entries(registry(1), registry(wrong))

    def test_invalid_minimum_does_not_default_to_no_minimum(self):
        entry = {"id": "community.demo", "github_spec": "owner/demo", "api_version": "0.0.3"}
        self.fetch.return_value = b""
        for minimum in (False, 0, "", [], {}):
            with self.subTest(minimum=minimum), self.assertRaisesRegex(ValueError, "invalid min_iris_version"):
                community.check_entry(dict(entry, min_iris_version=minimum), Path("iris"), "0.0.67", self.root)
        self.fetch.assert_not_called()

    def test_frozen_tag_keeps_its_bytes_but_a_new_release_can_be_checked(self):
        pid = "community.demo"
        entry = {"id": pid, "github_spec": "owner/demo", "api_version": "0.0.3"}
        raw = json.dumps({"schema_version": 2, "entries": [entry]}).encode()
        self.registry.write_bytes(raw)

        def archive(version, label):
            stream = io.BytesIO()
            with zipfile.ZipFile(stream, "w") as package:
                manifest = dict(id=pid, name=label, version=version, api_version="0.0.3")
                package.writestr("plugin.json", json.dumps(manifest))
            return stream.getvalue()

        original = archive("0.0.1", "original")
        _, pins = legacy_snapshot.inputs()
        pins["community"] = {pid: {"tag": "v0.0.1", "sha256": sha256(original).hexdigest(), "size": len(original)}}
        fixture = self.root / "pins.json"
        fixture.write_text(json.dumps(pins), encoding="utf-8")
        self.enterContext(patch.object(legacy_snapshot, "PINS", fixture))
        host = self.enterContext(patch.object(community.subprocess, "run"))
        self.enterContext(redirect_stdout(io.StringIO()))

        def check(version, data):
            sums = f"{sha256(data).hexdigest()}  {pid}-v{version}.irisplugin\n".encode()
            self.fetch.side_effect = [raw, sums, data]
            report = dict(ok=True, plugin_id=pid, version=version, api_version="0.0.9")
            host.return_value = subprocess.CompletedProcess([], 0, json.dumps(report))
            community.main()

        with self.assertRaisesRegex(ValueError, "frozen"):
            check("0.0.1", archive("0.0.1", "repacked"))
        host.assert_not_called()
        check("0.0.1", original)
        check("0.0.2", archive("0.0.2", "new"))
        self.assertEqual(host.call_count, 2)
