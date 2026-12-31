"""Synthetic GitHub pages and locally signed, inert archives. No network or credentials."""
from dataclasses import replace
from datetime import datetime, timezone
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

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT / "tests/probes/community"))
import topics
from test_package import _openssl_with_ed25519_rawin

PID = "sample.reader"
MIT = (ROOT / "LICENSE-MIT").read_bytes()
APACHE = (ROOT / "third_party/gpui_renderer_d3d11/LICENSE-APACHE").read_bytes()


def repository(rid, **changes):
    created = datetime.fromtimestamp(rid, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    return dict(id=rid, full_name=f"author/reader-{rid}", created_at=created, topics=["iris-plugin"],
                private=False, fork=False, archived=False, stargazers_count=0, license={"spdx_id": "MIT"}) | changes


def pages(*items):
    def read(low, high, page):
        selected = [repo for repo in items if low <= repo["id"] < high]
        start = 99 * (page - 1)  # Deliberately repeat a hit between pages.
        return topics.encode(dict(total_count=len(selected), incomplete_results=False, items=selected[start:start+100]))
    return read


class TopicPageTests(unittest.TestCase):
    def test_shards_deduplicate_stable_ids_and_do_not_rank_by_stars(self):
        repos = [repository(i) for i in range(1, 1005)]
        found = topics.repositories(0, 1024, pages(*repos))
        self.assertEqual(set(found), set(range(1, 1005)))
        self.assertEqual(found[1]["full_name"], "author/reader-1")
        self.assertEqual(found[1004]["full_name"], "author/reader-1004")
        with self.assertRaisesRegex(topics.Incomplete, "search_ceiling"):
            topics.repositories(0, 1, lambda *_: topics.encode(
                dict(total_count=1001, incomplete_results=False, items=[])))
        for same, reason in ((repository(1, full_name="other/user"), "conflicting_repository"),
                             (repository(1025), "wrong_shard")):
            raw = topics.encode(dict(total_count=2, incomplete_results=False, items=[repository(1), same]))
            with self.subTest(reason=reason), self.assertRaisesRegex(topics.Incomplete, reason):
                topics.repositories(0, 1024, lambda *_: raw)

    def test_generated_pages_fit_the_manual_schema_without_truncating_large_results(self):
        rows = {}
        for n in range(1003):
            pid = f"reader.{n}"
            entry = dict(id=pid, name="Reader", summary="A local preview", kind="tool",
                         github_spec=f"sample/reader-{n}", api_version="0.0.9")
            rows[pid] = topics.Listing(n + 1, "a" * 64, "0.0.1", "b" * 64, "c" * 64, entry)
        output = topics.directories(rows, 100)
        self.assertEqual(len(output), 4)
        self.assertEqual(output, topics.directories(dict(reversed(rows.items())), 100))
        ids = []
        for raw in output:
            self.assertLessEqual(len(raw), topics.community.REGISTRY_LIMIT)
            directory = json.loads(raw)
            ids.extend(e["id"] for e in topics.community.verified_entries(directory, directory))
        self.assertEqual(ids, sorted(rows))


class SignedCaptures:
    def __init__(self, work):
        self.work = Path(work)
        self.openssl = _openssl_with_ed25519_rawin()
        if self.openssl is None:
            raise unittest.SkipTest("OpenSSL with Ed25519 pkeyutl -rawin required for signed Topic captures")
        # This key exists only for this fixture. No update or author keys.
        self.crypto("genpkey", "-algorithm", "ed25519", "-out", "fixture.pem")
        self.public = self.crypto("pkey", "-in", "fixture.pem", "-pubout", "-outform", "DER")[-32:]

    def crypto(self, *arguments):
        return subprocess.run([self.openssl, *arguments], check=True, capture_output=True,
                              timeout=10, cwd=self.work).stdout

    def capture(self, rid=1, version="0.0.1", *, pid=PID, extra=None, **changes):
        manifest = json.loads((ROOT / "examples/plugins/slate-minimal/plugin.json").read_bytes())
        manifest.update(id=pid, version=version, **changes)
        stream = io.BytesIO()
        with zipfile.ZipFile(stream, "w") as archive:
            archive.writestr(zipfile.ZipInfo("plugin.json"), topics.encode(manifest))
            if extra:
                archive.writestr(zipfile.ZipInfo(extra), b"unexecuted")
        raw = stream.getvalue()
        filename = f"{pid}-v{version}.irisplugin"
        sums = f"{sha256(raw).hexdigest()}  {filename}\n".encode()
        (self.work / "sums").write_bytes(sums)
        signature = self.crypto("pkeyutl", "-sign", "-rawin", "-inkey", "fixture.pem", "-in", "sums")
        repo = repository(rid)["full_name"]
        release = dict(draft=False, prerelease=False, tag_name=f"v{version}", body="Preview",
                       html_url=f"https://github.com/{repo}/releases/tag/v{version}",
                       assets=[{"name": filename, "size": len(raw)}])
        return topics.Capture(release, pid, "0.0.43", MIT, sums, signature, raw)


class SignedTopicTests(unittest.TestCase):
    def setUp(self):
        fixture = SignedCaptures(self.enterContext(tempfile.TemporaryDirectory()))
        self.openssl = fixture.openssl
        self.capture = fixture.capture
        keys = {(n, repository(n)["full_name"]): fixture.public for n in (1, 2)}
        self.replay = topics.TopicReplay(0, 1024, host="0.0.67", openssl=self.openssl, keys=keys,
                                         licenses={sha256(MIT).hexdigest(): "MIT", sha256(APACHE).hexdigest(): "Apache-2.0"})
        self.first = self.capture()
        self.enterContext(patch.object(topics.community, "fetch", side_effect=AssertionError("offline")))

    def test_real_archive_in_large_search_no_label_or_name_shortcut(self):
        items = [repository(1), repository(2, topics=[], labels=["iris-plugin"]),
                 repository(3, archived=True), repository(4, private=True)]
        items.extend(repository(n, fork=True) for n in range(5, 1005))
        with patch.object(subprocess, "run", wraps=subprocess.run) as calls:
            found = self.replay.refresh(2000, pages(*items), {1: self.first})
            calls.assert_called_once()
            self.assertEqual(calls.call_args.args[0][:3], [self.openssl, "pkeyutl", "-verify"])
        self.assertTrue(found.complete)
        self.assertEqual(len(found.audit), 1)
        self.assertEqual(len(found.findings), 1004)
        entry, = json.loads(found.pages[0])["entries"]
        self.assertEqual((entry["id"], entry["github_spec"], entry["kind"]), (PID, "author/reader-1", "theme"))
        self.assertFalse({"featured", "approved", "granted", "official"} & entry.keys())
        again = self.replay.refresh(2001, pages(*reversed(items)), {1: self.first})
        self.assertEqual(again.revision, found.revision)
        self.assertEqual(again.new_findings, ())

    def test_invalid_release_is_quarantined_before_display(self):
        asset, = self.first.release["assets"]
        wrong_size = dict(self.first.release, assets=[dict(asset, size=float(asset["size"]))])
        bad = [
            (replace(self.first, signature=bytes(64)), "signature"),
            (replace(self.first, sums=self.first.sums + b"\n"), "signature"),
            (replace(self.first, archive=self.first.archive + b"."), "archive_digest"),
            (replace(self.first, license_text=b""), "unverified_license"),
            (replace(self.first, min_iris_version="0.0.68"), "minimum_host"),
            (replace(self.first, release=dict(self.first.release, draft=True)), "release_identity"),
            (replace(self.first, release=wrong_size), "release_identity"),
            (self.capture(pid="iris.guides"), "invalid_package"),
            (self.capture(pid="community.slate"), "source_changed"),
            (self.capture(entry="plugin.wasm"), "entry_point"),
            (self.capture(extra="../wrong"), "invalid_package"),
            (self.capture(api_version="0.0.8"), "invalid_package"),
        ]
        for n, (sample, reason) in enumerate(bad):
            result = self.replay.refresh(2000+n, pages(repository(1)), {1: sample})
            with self.subTest(reason=reason):
                self.assertEqual(result.pages, ())
                self.assertIn((1, reason), result.findings)

    def test_same_id_same_release_and_source_substitution(self):
        both = pages(repository(1), repository(2))
        duplicate = self.capture(2)
        conflict = self.replay.refresh(2000, both, {1: self.first, 2: duplicate})
        self.assertEqual(conflict.findings, ((1, "duplicate_id"), (2, "duplicate_id")))
        self.assertEqual(conflict.pages, ())
        original = self.replay.refresh(2001, pages(repository(1)), {1: self.first})
        takeover = self.replay.refresh(2002, both, {1: self.first, 2: duplicate})
        self.assertIn((2, "source_changed"), takeover.findings)
        self.assertEqual(takeover.pages, original.pages)
        changed = self.replay.refresh(2003, pages(repository(1)), {1: self.capture(name="Repacked")})
        self.assertIn((1, "replaced_version"), changed.findings)
        self.assertEqual(changed.pages, ())

    def test_corrupt_or_interrupted_page_generation_cannot_commit_even_part_of_a_scan(self):
        page = pages(repository(1))
        before = self.replay.refresh(2000, page, {1: self.first})
        update = self.capture(version="0.0.3", name="Changed")
        for n, fault in enumerate(({"return_value": (b"{}",)}, {"return_value": before.pages},
                                   {"return_value": ()}, {"side_effect": PermissionError()})):
            with self.subTest(attempt=n), patch.object(topics, "directories", **fault):
                result = self.replay.refresh(2001+n, page, {1: update})
                self.assertFalse(result.complete)
                self.assertEqual(result.observed_at, 2000)
                self.assertEqual(result.revision, before.revision)
        fresh = self.replay.refresh(2010, page, {1: update})
        self.assertIn((1, "release_changed"), fresh.findings)
        self.assertNotEqual(fresh.revision, before.revision)
        replayed = self.replay.refresh(2011, page, {1: self.first})
        self.assertIn((1, "older_release_replayed"), replayed.findings)

    def test_withdrawal_overrides_an_interrupted_rebuild_and_keeps_unrelated_work(self):
        # Equal display names do not make these different IDs the same package.
        page = pages(repository(1), repository(2))
        samples = {1: self.first, 2: self.capture(2, pid="second.reader")}
        before = self.replay.refresh(2000, page, samples)
        self.assertEqual(len(before.audit), 2)
        with patch.object(topics, "directories", side_effect=PermissionError()):
            hidden = self.replay.withdraw(PID)
        self.assertFalse(hidden.complete)
        self.assertEqual(hidden.pages, ())
        self.assertEqual(self.replay.refresh(2001, page, {}).pages, ())
        recovered = self.replay.refresh(2002, page, samples)
        self.assertEqual([entry["id"] for entry in json.loads(recovered.pages[0])["entries"]], ["second.reader"])
        self.assertEqual(self.replay.withdraw(PID).new_findings, ())
        missing = self.replay.refresh(2003, pages(), {})
        self.assertTrue(missing.complete)
        self.assertIn((2, "not_listed"), missing.findings)
        self.assertEqual(self.replay.refresh(2004, page, samples).pages, recovered.pages)

    def test_partial_scan_withdrawal_stale_cache_and_recovery(self):
        page = pages(repository(1))
        first = self.replay.refresh(2000, page, {1: self.first})
        for n, (reader, assets) in enumerate([
            (page, {}), (lambda *_: b'{"message":"rate limited"}', {}),
            (lambda *_: b'{"total_count":1,"incomplete_results":false,"items":[]}', {}),
            (lambda *_: b'{"items":[], "items":[]}', {}),
        ]):
            stale = self.replay.refresh(2001+n, reader, assets)
            self.assertFalse(stale.complete)
            self.assertEqual((stale.revision, stale.observed_at), (first.revision, 2000))
        recovered = self.replay.refresh(2010, page, {1: self.first})
        self.assertTrue(recovered.complete)
        self.assertEqual(recovered.pages, first.pages)
        self.assertEqual(self.replay.withdraw(PID.upper(), "0.0.1").pages, ())
        self.assertEqual(self.replay.refresh(2000, page, {1: self.first}).pages, ())
        self.assertEqual(self.replay.refresh(2011, page, {1: self.first}).findings, ((1, "withdrawn"),))
        updated = self.capture(version="0.0.5", permissions=["ui_theme", "read_state"],
                               dependencies=[dict(id="other.provider", min_version="0.0.1",
                                                  github_spec="other/provider", feature="Playback")])
        changed = self.replay.refresh(2012, pages(repository(1, license={"spdx_id": "Apache-2.0"})),
                                      {1: replace(updated, license_text=APACHE)})
        self.assertEqual({code for _, code in changed.findings},
                         {"permissions_hint_changed", "license_changed", "dependencies_changed", "release_changed"})
        self.assertEqual(changed.audit[0].version, "0.0.5")
        self.replay.withdraw(PID)
        self.assertEqual(self.replay.refresh(2013, page, {1: updated}).pages, ())


if __name__ == "__main__":
    unittest.main()
