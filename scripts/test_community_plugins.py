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
        self.original = community.BASELINE.read_bytes()
        self.git = self.enterContext(patch.object(legacy_snapshot, "git", return_value=self.original))
        self.enterContext(patch.object(community, "BASELINE", self.registry))
        self.enterContext(patch.object(sys, "argv", ["community_plugins.py", "iris", "0.0.67"]))
        self.fetch = self.enterContext(patch.object(community, "fetch"))

    def test_two_matching_directories_cannot_drop_a_promised_package(self):
        entries = json.loads(self.original)["entries"]
        extra = {"id": "community.new", "github_spec": "author/new", "api_version": "0.0.9"}
        with patch.object(community, "check_entry") as check:
            renamed = dict(entries[-1], id=entries[-1]["id"].upper())
            for staged in (entries[:-1], [*entries[:-1], extra], [*entries[:-1], renamed]):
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

    def test_matching_catalogs_cannot_transfer_a_promised_source_before_handoff(self):
        # Keep all six IDs, names, author strings and homepages. Neither the
        # candidate nor the latest public copy is an independent source record.
        entries = json.loads(self.original)["entries"]
        self.assertEqual(len(entries), 6)
        with patch.object(community, "check_entry") as check:
            for original in entries:
                with self.subTest(pid=original["id"]):
                    staged = [dict(e, github_spec="successor/same-name") if e == original else e for e in entries]
                    raw = json.dumps({"schema_version": 2, "entries": staged}).encode()
                    self.registry.write_bytes(raw)
                    self.fetch.return_value = raw
                    with self.assertRaisesRegex(ValueError, "source.*handoff"):
                        community.main()
            check.assert_not_called()
            self.fetch.assert_not_called()

    def test_changed_candidate_requires_matching_frozen_history_even_in_shallow_checkout(self):
        candidate = json.loads(self.original)
        candidate["entries"][0]["github_spec"] = candidate["entries"][0]["github_spec"].upper()
        raw = json.dumps(candidate).encode()
        self.registry.write_bytes(raw)
        self.fetch.return_value = raw
        with patch.object(community, "check_entry") as check:
            for unavailable in (None, raw, self.original + b" "):
                self.git.return_value = unavailable
                with self.subTest(missing=unavailable is None), self.assertRaisesRegex(ValueError, "frozen registry"):
                    community.main()
            self.fetch.assert_not_called()
            check.assert_not_called()
            self.git.return_value = self.original
            community.main()
            self.assertEqual(check.call_count, 6)

    def test_duplicate_live_fields_cannot_hide_a_different_inventory(self):
        raw = self.original
        self.registry.write_bytes(raw)
        self.fetch.return_value = b'{"entries":[],' + raw[1:]
        with patch.object(community, "check_entry") as check, self.assertRaisesRegex(ValueError, "duplicate"):
            community.main()
        check.assert_not_called()
        self.git.assert_not_called()

    def test_failed_refresh_or_older_directory_does_not_fall_back_to_cached_entries(self):
        self.registry.write_bytes(self.original)
        old = json.loads(self.original)
        del old["entries"][-1]
        with patch.object(community, "check_entry") as check:
            self.fetch.side_effect = subprocess.CalledProcessError(22, ["curl"])
            with self.assertRaises(subprocess.CalledProcessError):
                community.main()
            self.fetch.side_effect = None
            self.fetch.return_value = json.dumps(old).encode()
            with self.assertRaisesRegex(ValueError, "entire live"):
                community.main()
            check.assert_not_called()
            self.assertEqual(self.registry.read_bytes(), self.original)

    def test_manual_catalog_cannot_silently_accept_a_new_trust_or_discovery_schema(self):
        candidate = json.loads(self.original)
        for changes in ({"revocations": ["community.slate"]}, {"partial": True}):
            altered = dict(candidate, **changes)
            for staged in (candidate, altered):
                with self.subTest(change=changes), self.assertRaises(ValueError):
                    community.verified_entries(staged, altered)
        for changes in ({"revoked": True}, {"official": True}, {"approved": True}, {"topics": ["iris-plugin"]}):
            entries = [dict(candidate["entries"][0], **changes), *candidate["entries"][1:]]
            altered = dict(candidate, entries=entries)
            with self.subTest(change=changes), self.assertRaises(ValueError):
                community.verified_entries(altered, altered)
        large = dict(candidate, entries=[{"id": f"item-{n}"} for n in range(1001)])
        with self.assertRaises(ValueError):
            community.verified_entries(large, large)
        with self.assertRaisesRegex(ValueError, "Oversized"):
            community.committed_directory(self.original + b" " * (512 << 10), legacy_snapshot.inputs()[1])

    def test_reject_reserved_or_ambiguous_identity_before_archive_lookup(self):
        entry = {"id": "community.demo", "github_spec": "owner/demo", "api_version": "0.0.3"}
        bad = [dict(entry, id=pid) for pid in ("Iris.webdav", "a..b", ".", "test.nul", 2)]
        bad.extend(dict(entry, github_spec=repo) for repo in
                   ("owner/..", "owner/repo.GIT", "bad--owner/demo", "owner-/demo", "/demo", None))
        for changed in bad:
            with self.subTest(identity=changed), self.assertRaises(ValueError):
                community.check_entry(changed, Path("iris"), "0.0.67", self.root)
        self.fetch.assert_not_called()

    def test_shared_author_checksum_list_is_scoped_to_one_id(self):
        digest = "1" * 64
        name = "reader-v0.0.5.irisplugin"
        release = f"{digest}  {name}\r\n".encode()
        alias = f"{digest} *reader.irisplugin\n".encode()
        sibling = b"0" * 64 + b"  reader-v2-v0.0.1.irisplugin\n"
        self.assertEqual(community.release_asset("reader", sibling + release + alias), (digest, name, "0.0.5"))
        for invalid in (release * 2, alias, release + alias * 2, release + b"\n" * 65536,
                        release.replace(b"0.0.5", b"0.0.05"), release.replace(b"reader-", b"../reader-")):
            with self.subTest(size=len(invalid)), self.assertRaises(ValueError):
                community.release_asset("reader", invalid)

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

    def test_older_latest_is_not_an_authorized_rollback(self):
        entry = json.loads(self.original)["entries"][-1]
        pin = legacy_snapshot.inputs()[1]["community"][entry["id"]]
        self.fetch.return_value = ("a" * 64 + f"  {entry['id']}-v0.0.9.irisplugin\n").encode()
        with self.assertRaisesRegex(ValueError, "older than frozen"):
            community.check_entry(entry, Path("iris"), "0.0.67", self.root, frozen=pin)
        self.fetch.assert_called_once()

    def test_failed_host_check_preserves_existing_archive_and_selection(self):
        pid = "sample.reader"
        entry = dict(id=pid, github_spec="owner/reader", api_version="0.0.3")
        stream = io.BytesIO()
        with zipfile.ZipFile(stream, "w") as archive:
            archive.writestr("plugin.json", json.dumps(dict(id=pid, version="0.0.1", api_version="0.0.3")))
        data = stream.getvalue()
        name = f"{pid}-v0.0.1.irisplugin"
        sums = f"{sha256(data).hexdigest()}  {name}\n".encode()
        # A maintainer may reuse an output directory. A matching name there
        # must never become scratch space, even if linked to a retained package.
        prior = self.root / "package.irisplugin"
        prior.write_bytes(b"previous selected bytes")
        (self.root / name).hardlink_to(prior)
        (self.root / "selected.json").write_bytes(b'{"pinned":true,"enabled":false}')

        def snapshot():
            return {p.name: (p.stat().st_ino, p.read_bytes()) for p in self.root.iterdir()}

        before = snapshot()
        for failure in (subprocess.CompletedProcess([], 1, b'{"ok":false}'),
                        subprocess.TimeoutExpired("iris", 90)):
            self.fetch.side_effect = [sums, data]
            with self.subTest(error=type(failure).__name__), patch.object(
                    community.subprocess, "run", side_effect=[failure]) as host:
                with self.assertRaises((ValueError, subprocess.TimeoutExpired)):
                    community.check_entry(entry, Path("iris"), "0.0.67", self.root)
                self.assertEqual(snapshot(), before)
                self.assertFalse(Path(host.call_args.args[0][-1]).exists())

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
        frozen_sums = f"{sha256(original).hexdigest()}  {pid}-v0.0.1.irisplugin\n".encode()
        pins["registry_sha256"] = sha256(raw).hexdigest()
        pins["community"] = {pid: {"tag": "v0.0.1", "sha256": sha256(original).hexdigest(), "size": len(original),
                                   "sums_sha256": sha256(frozen_sums).hexdigest()}}
        fixture = self.root / "pins.json"
        fixture.write_text(json.dumps(pins), encoding="utf-8")
        self.enterContext(patch.object(legacy_snapshot, "PINS", fixture))
        host = self.enterContext(patch.object(community.subprocess, "run"))
        self.enterContext(redirect_stdout(io.StringIO()))

        def check(version, data, extra=b""):
            sums = f"{sha256(data).hexdigest()}  {pid}-v{version}.irisplugin\n".encode() + extra
            self.fetch.side_effect = [raw, sums, data]
            report = dict(ok=True, plugin_id=pid, version=version, api_version="0.0.9")
            host.return_value = subprocess.CompletedProcess([], 0, json.dumps(report))
            community.main()

        with self.assertRaisesRegex(ValueError, "frozen"):
            check("0.0.1", archive("0.0.1", "repacked"))
        with self.assertRaisesRegex(ValueError, "frozen"):
            check("0.0.1", original, b"\n")
        pins["community"][pid]["size"] += 1
        fixture.write_text(json.dumps(pins), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "size"):
            check("0.0.1", original)
        pins["community"][pid]["size"] -= 1
        fixture.write_text(json.dumps(pins), encoding="utf-8")
        new = archive("0.0.2", "new")
        for extra in (b"0" * 64 + b"  community.demo.irisplugin\n",
                      b"0" * 64 + b"  community.demo-v0.0.3-rc.irisplugin\n",
                      b"invalid  community.demo-v0.0.3.irisplugin\n"):
            with self.subTest(extra=extra), self.assertRaisesRegex(ValueError, "SHA256SUMS"):
                check("0.0.2", new, extra)
        host.assert_not_called()
        check("0.0.1", original)
        check("0.0.2", new, sha256(new).hexdigest().encode() + b" *community.demo.irisplugin\r\n")
        self.assertEqual(host.call_count, 2)


if __name__ == "__main__":
    unittest.main()
