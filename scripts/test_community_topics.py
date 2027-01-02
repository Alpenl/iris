"""Synthetic GitHub pages and locally signed, inert archives. No network or credentials."""
from contextlib import redirect_stdout
from dataclasses import replace
from datetime import datetime, timezone
from hashlib import sha256
import io
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
from release import community_audit as audit, community_catalog as catalog, community_topics as topics
from test_package import _openssl_with_ed25519_rawin

PID = "sample.reader"
MIT = (ROOT / "LICENSE-MIT").read_bytes()
APACHE = (ROOT / "third_party/gpui_renderer_d3d11/LICENSE-APACHE").read_bytes()
wasm_fixture = runpy.run_path(str(ROOT / "tools/cli/tests/author_archive.py"))["minimal_v2_wasm"]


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

    def sign(self, message):
        (self.work / "message").write_bytes(message)
        return self.crypto("pkeyutl", "-sign", "-rawin", "-inkey", "fixture.pem", "-in", "message")

    def capture(self, rid=1, version="0.0.1", *, pid=PID, extra=None, guest=None, **changes):
        manifest = json.loads(guest or (ROOT / "examples/plugins/slate-minimal/plugin.json").read_bytes())
        manifest.update(id=pid, version=version, **changes)
        stream = io.BytesIO()
        with zipfile.ZipFile(stream, "w") as archive:
            archive.writestr(zipfile.ZipInfo("plugin.json"), topics.encode(manifest))
            if guest and manifest.get("entry") == "plugin.wasm":
                archive.writestr(zipfile.ZipInfo("plugin.wasm"), wasm_fixture())
            if extra:
                archive.writestr(zipfile.ZipInfo(extra), b"unexecuted")
        return self.signed_archive(rid, pid, version, stream.getvalue())

    def signed_archive(self, rid, pid, version, raw):
        filename = f"{pid}-v{version}.irisplugin"
        sums = f"{sha256(raw).hexdigest()}  {filename}\n".encode()
        signature = self.sign(sums)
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
        self.replay = topics.TopicIndex(0, 1024, host="0.0.67", openssl=self.openssl, keys=keys,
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

    def test_repeated_issue_code_is_new_for_a_distinct_archive_and_older_unseen_release_is_rejected(self):
        source = pages(repository(1))
        self.replay.refresh(2000, source, {1: self.first})
        for i in (3, 5):
            update = self.capture(version=f"0.0.{i}")
            changed = self.replay.refresh(2000+i, source, {1: update})
            self.assertIn((1, "release_changed"), changed.new_findings)
            self.assertFalse(self.replay.refresh(2001+i, source, {1: update}).new_findings)
        unseen = self.replay.refresh(2010, source, {1: self.capture(version="0.0.4")})
        self.assertIn((1, "older_release_replayed"), unseen.findings)
        self.assertEqual(unseen.pages, ())

    def test_only_the_approved_license_of_the_exact_dependency_source_counts(self):
        dependency = dict(id="other.provider", min_version="0.0.1", github_spec="author/reader-2", feature="Playback")
        consumer = self.capture(dependencies=[dependency])
        provider = self.capture(2, pid=dependency["id"])
        first = self.replay.refresh(2000, pages(repository(1), repository(2)), {1: consumer, 2: provider})
        self.assertEqual(first.findings, ((1, "new"), (2, "new")))
        changed = self.replay.refresh(2001, pages(repository(1), repository(2, license={"spdx_id": "Apache-2.0"})),
                                      {1: consumer, 2: replace(provider, license_text=APACHE)})
        self.assertIn((1, "dependency_license_changed"), changed.findings)
        self.assertIn((2, "license_changed"), changed.findings)
        missing = self.replay.refresh(2002, pages(repository(1)), {1: consumer})
        self.assertIn((1, "dependency_license_unverified"), missing.findings)
        self.assertEqual(missing.audit[0].plugin_id, PID)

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
                         {"permissions_hint_changed", "license_changed", "dependencies_changed", "release_changed",
                          "dependency_license_unverified"})
        self.assertEqual(changed.audit[0].version, "0.0.5")
        self.replay.withdraw(PID)
        self.assertEqual(self.replay.refresh(2013, page, {1: updated}).pages, ())


def record_capture(root, at, items, *, incremental=False, first=0, stop=1024):
    metadata = dict(first=first, stop=stop, observed_at=at, incremental=incremental)
    (root / "capture.json").write_bytes(topics.encode(metadata))
    reader = pages(*(repository(i) for i in items))
    (root / "pages").mkdir(parents=True, exist_ok=True)

    def store(low, high, page):
        raw = reader(low, high, page)
        (root / "pages" / f"{low}-{high}-{page}.json").write_bytes(raw)
        return raw

    topics.repositories(first, stop, store)
    for rid, item in items.items():
        folder = root / "releases" / str(rid)
        folder.mkdir(parents=True, exist_ok=True)
        meta = dict(release=item.release, plugin_id=item.plugin_id, min_iris_version=item.min_iris_version)
        for name, data in (("release.json", topics.encode(meta)), ("LICENSE", item.license_text),
                           ("SHA256SUMS", item.sums), ("SHA256SUMS.sig", item.signature),
                           ("package.irisplugin", item.archive)):
            (folder / name).write_bytes(data)

class StaticCatalogTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.author = SignedCaptures(self.enterContext(tempfile.TemporaryDirectory()))
        self.authority = SignedCaptures(self.enterContext(tempfile.TemporaryDirectory()))
        self.openssl = self.authority.openssl
        self.directory = self.root / "directory"
        self.cache = self.root / "cache"
        self.capture = self.root / "capture"
        (self.capture / "pages").mkdir(parents=True)
        self.policy_path = self.root / "policy.json"
        self.settings = dict(source="directory/review", directory_key=self.authority.public.hex(),
                             host_version="0.0.67", max_age_seconds=300,
                             keys=[dict(repository_id=i, repository=repository(i)["full_name"],
                                        public_key=self.author.public.hex()) for i in (1, 2)],
                             licenses={sha256(MIT).hexdigest(): "MIT"},
                             revocations=dict(publishers=[], repositories=[], versions={}))
        self.policy_path.write_bytes(topics.encode(self.settings))
        self.policy = catalog.policy_file(self.policy_path)
        self.first = self.author.capture()
        self.record(2000, {1: self.first})
        self.enterContext(patch.object(topics.community, "fetch", side_effect=AssertionError("offline")))

    def record(self, at, items, **changes):
        record_capture(self.capture, at, items, **changes)

    def scan(self, now=2010):
        return catalog.collect(self.directory, self.capture, self.policy, now, self.openssl)

    def stage(self, now=2010, signature=None):
        approval = signature if signature is not None else self.authority.sign(self.scan(now).statement)
        return catalog.stage(self.directory, self.capture, self.policy, approval, now, self.openssl)

    def refresh(self, now=2010):
        return catalog.refresh(self.cache, self.directory, self.policy, now, self.openssl)

    def view(self, now=2010, **kwargs):
        return catalog.view(self.cache, self.policy, now, self.openssl, **kwargs)

    def test_cli_commands_expose_only_signed_pages_and_report_the_last_observation_offline(self):
        def run(name, *arguments, expected=0):
            argv = [name, "--policy", str(self.policy_path), *map(str, arguments)]
            with redirect_stdout(io.StringIO()) as output, patch.object(catalog.time, "time", return_value=2010):
                self.assertEqual(catalog.main(argv, openssl=self.openssl), expected)
            return json.loads(output.getvalue())

        source = ("--directory", self.directory)
        capture = (*source, "--capture", self.capture)
        cache = ("--cache", self.cache)
        candidate = run("scan", *capture)
        self.assertFalse(self.directory.exists())
        self.assertEqual(candidate["status"], "candidate")
        sig = self.root / "approval"
        sig.write_bytes(self.authority.sign(candidate["statement"].encode()))
        staged = run("stage", *capture, "--signature", sig)
        refreshed = run("refresh", *source, *cache)
        self.assertEqual(candidate["snapshot_sha256"], staged["snapshot_sha256"])
        self.assertEqual(staged["entries"], refreshed["entries"])
        self.assertEqual(run("show", *cache)["entries"], refreshed["entries"])
        self.directory.rename(self.root / "offline")
        offline = run("refresh", *source, *cache, expected=1)
        self.assertEqual(offline["status"], "unverified")
        self.assertEqual(offline["entries"], refreshed["entries"])
        self.assertEqual(offline["observed_at"], 2000)

    def test_unavailable_checker_never_downgrades_an_executable_to_a_manifest_only_check(self):
        known = self.stage()
        guest = (ROOT / "tests/fixtures/learning/document-viewer/plugin.json").read_bytes()
        executable = self.author.capture(2, pid="other.reader", guest=guest)
        self.record(2001, {2: executable})
        with self.assertRaisesRegex(topics.Incomplete, "static_checker_required"):
            self.scan()
        # An incorrectly pinned binary cannot participate in scan or stage.
        tool = self.root / "iris-cli"
        tool.write_bytes(b"not a real checker")
        tool.chmod(0o700)
        args = ["scan", "--policy", str(self.policy_path), "--directory", str(self.directory),
                "--capture", str(self.capture), "--cli", str(tool.resolve()), "--cli-sha256", "0" * 64]
        with redirect_stdout(io.StringIO()) as output, patch.object(catalog.time, "time", return_value=2010):
            self.assertEqual(catalog.main(args, openssl=self.openssl), 1)
        report = json.loads(output.getvalue())
        self.assertEqual(report["snapshot_sha256"], known.digest)
        self.assertEqual(report["status"], "unverified")
        self.assertEqual(self.refresh().digest, known.digest)

    def test_manual_audit_rechecks_signatures_without_topic_and_keeps_team_trial_unregistered(self):
        pid = "studio.document-viewer"
        guest = (ROOT / "tests/fixtures/learning/document-viewer/plugin.json").read_bytes()
        team = self.author.capture(2, pid=pid, guest=guest)
        self.record(2000, {1: self.first, 2: team})
        for rid in (1, 2):
            target = self.capture / f"releases/{rid}/repository.json"
            target.write_bytes(topics.encode(repository(rid, topics=[])))
        entry = dict(id=PID, github_spec="author/reader-1", api_version="0.0.9", permissions_hint=["ui_theme"],
                     min_iris_version="0.0.43")
        proposed = dict(entry, id=pid, github_spec="author/reader-2", api_version="0.0.10",
                        permissions_hint=["read_selected_resource"])
        raw = topics.encode(dict(schema_version=2, entries=[entry]))
        review = dict(id=PID, repository=entry["github_spec"], version="0.0.1", sha256="0" * 64,
                      publisher=sha256(self.author.public).hexdigest(), featured=True)

        def inspect(previous=None, now=2010, cli=None):
            return audit.audit(raw, trials={pid: proposed}, capture=self.capture, policy=self.policy,
                               reviews=[review], previous=previous, openssl=self.openssl, now=now, cli=cli)

        missing = inspect()
        self.assertNotIn(pid, missing["observations"])
        self.assertTrue(any(row["reason"] == "static_checker_required" for row in missing["notices"].values()))
        # Model only the external checker's response in the fast Python suite.
        # signed_matrix.py --cli exercises the actual checker and signed archives.
        checker = self.root / "iris-cli"
        checksum = sha256(team.archive).hexdigest()
        reply = dict(ok=True, scope="local_v2_archive", digest_matched=True, sha256=checksum, size=len(team.archive),
                     api_version="0.0.10", diagnostics=[], verification="UNVERIFIED",
                     id=pid, version=team.release["tag_name"][1:], minimum_api=proposed["api_version"],
                     permissions=proposed["permissions_hint"], runtime_executed=False, grants=[],
                     publishable=False, signed=False, wasm_check="sections_imports_exports")
        run = subprocess.run

        def answer(args, **opts):
            if args[0] != str(checker):
                return run(args, **opts)
            self.assertEqual(args[1:], ["check", "--sha256", checksum, "candidate.irisplugin"])
            self.assertEqual((opts["cwd"] / args[-1]).read_bytes(), team.archive)
            return subprocess.CompletedProcess(args, 0, stdout=topics.encode(reply))

        self.enterContext(patch.object(subprocess, "run", side_effect=answer))
        for override in (dict(runtime_executed=True), dict(grants=["read_selected_resource"]), dict(ok=False),
                         dict(sha256="0" * 64), dict(wasm_check="no_entry"), dict(size=float(len(team.archive)))):
            with self.subTest(override=override), patch.dict(reply, override):
                self.assertNotIn(pid, inspect(cli=checker)["observations"])
        checked = inspect(cli=checker)
        self.assertEqual(set(checked["observations"]), {pid, PID})
        self.assertNotIn(pid, checked["supported"])
        self.assertNotIn(PID, checked["supported"])
        trial, = [row for row in checked["official"] if row.get("candidate_id") == pid]
        self.assertIsNone(trial["id"])
        self.assertEqual(trial["proposed"]["repository"], proposed["github_spec"])
        self.assertEqual(trial["signature"], "not_verified")
        self.assertIn("reviewed_identity_changed", {n["reason"] for n in checked["notices"].values()})
        self.assertFalse(inspect(checked, cli=checker)["new_notices"])
        stale = inspect(checked, now=2300, cli=checker)
        self.assertEqual(stale["observations"], {})
        self.assertEqual(stale["last_observed"], checked["last_observed"])
        self.record(2002, {1: self.author.capture(name="Repacked"), 2: self.author.capture(2, pid=pid)})
        altered = inspect(stale)
        self.assertEqual(altered["last_observed"], checked["last_observed"])
        self.assertTrue({"candidate_manifest_mismatch", "replaced_version"} <=
                        {n["reason"] for n in altered["notices"].values()})
        self.policy["revocations"]["versions"][PID] = ["0.0.1"]
        revoked = inspect(altered)
        self.policy["revocations"]["versions"].clear()
        after = inspect(revoked)
        self.assertNotIn(PID, after["observations"])
        self.assertTrue(any(row["category"] == "revoked" for row in after["notices"].values()))

    def test_incremental_failure_preserves_prior_release_and_requires_full_recheck_if_policy_changes(self):
        self.stage()
        broken = replace(self.first, signature=b"!" * 64)
        self.record(2001, {1: broken}, incremental=True)
        update = self.stage()
        self.assertIn((1, "signature"), update.preview.findings)
        self.assertEqual(len(update.preview.audit), 1)
        self.record(2002, {}, incremental=True)
        with patch.dict(self.policy, keys={}), self.assertRaisesRegex(topics.Incomplete, "full_refresh_required"):
            self.scan()
        policy = dict(self.settings, directory_key=self.author.public.hex())
        self.policy_path.write_bytes(topics.encode(policy))
        with self.assertRaisesRegex(topics.Incomplete, "invalid_binding"):
            catalog.policy_file(self.policy_path)

    def test_manual_audit_checks_package_and_listed_dependencies_against_the_same_eligible_provider(self):
        dep = dict(id="other.provider", min_version="0.0.2", github_spec="author/reader-2", feature="Playback")
        consumer = self.author.capture(dependencies=[dep])
        provider = self.author.capture(2, pid=dep["id"], version="0.0.2")
        self.policy["licenses"][sha256(APACHE).hexdigest()] = "Apache-2.0"

        def replay(at, sample, *, listed=True, previous=None, alias=None):
            provider_id = alias or dep["id"]
            declaration = dict(id=PID, github_spec="author/reader-1", dependencies=[dep] if listed else [])
            entries = [declaration, dict(id=provider_id, github_spec=dep["github_spec"])]
            raw = topics.encode(dict(schema_version=2, entries=entries))
            self.record(at, {1: consumer, 2: sample})
            for rid in (1, 2):
                repo = repository(rid, topics=[])
                if rid == 2 and sample.license_text == APACHE:
                    repo["license"]["spdx_id"] = "Apache-2.0"
                (self.capture / f"releases/{rid}/repository.json").write_bytes(topics.encode(repo))
            return audit.audit(raw, previous=previous, capture=self.capture, policy=self.policy,
                               openssl=self.openssl, now=2010)

        def issues(report):
            return {n["reason"] for n in report["notices"].values() if n["id"] == PID}

        for listed in (True, False):
            with self.subTest(listed=listed):
                earlier = self.author.capture(2, pid=dep["id"])
                self.assertIn("dependency_license_unverified", issues(replay(2000, earlier, listed=listed)))
        valid = replay(2001, provider)
        self.assertNotIn("dependency_license_unverified", issues(valid))
        changed = replay(2002, replace(provider, license_text=APACHE), previous=valid, listed=False)
        self.assertIn("dependency_license_changed", issues(changed))
        repack = self.author.capture(2, pid=dep["id"], version="0.0.2", name="Different archive")
        self.assertIn("dependency_license_unverified", issues(replay(2003, repack, previous=valid)))
        alias = dep["id"].upper()
        renamed = replay(2004, self.author.capture(2, pid=alias, version="0.0.2"), previous=valid, alias=alias)
        self.assertNotIn(alias, renamed["last_observed"])
        self.assertTrue(any(n["reason"] == "handoff_required" for n in renamed["notices"].values()))

    def test_incremental_windows_must_touch_previous_coverage_on_either_side(self):
        self.record(2000, {}, first=10, stop=20)
        self.stage()
        pointer = self.directory / "current.json"
        saved = pointer.read_bytes()
        for first, stop in ((0, 9), (21, 30)):
            with self.subTest(first=first, stop=stop):
                self.record(2001, {}, first=first, stop=stop, incremental=True)
                with self.assertRaisesRegex(topics.Incomplete, "coverage_gap"):
                    self.stage()
                self.assertEqual(pointer.read_bytes(), saved)
        for at, first, stop, end in ((2001, 0, 10, 20), (2002, 20, 30, 30)):
            self.record(at, {}, first=first, stop=stop, incremental=True)
            header = self.stage().header
            self.assertEqual((header["first"], header["stop"]), (0, end))
            self.assertEqual(header["valid_until"], 2300)

    def test_read_only_candidate_and_separate_publisher_recheck_input_and_bind_review_to_exact_bytes(self):
        observation = self.scan()
        self.assertFalse(self.directory.exists())
        self.assertEqual(self.view()["status"], "unavailable")
        with self.assertRaisesRegex(topics.Incomplete, "unapproved_snapshot"):
            self.stage(signature=self.author.sign(observation.statement))
        self.assertFalse((self.directory / "current.json").exists())
        approval = self.authority.sign(observation.statement)
        self.record(2000, {1: self.author.capture(name="Different")})
        with self.assertRaisesRegex(topics.Incomplete, "unapproved_snapshot"):
            self.stage(signature=approval)
        self.record(2000, {1: self.first})
        self.stage(signature=approval)
        self.refresh()
        review = dict(id=PID, version="0.0.1", repository="author/reader-1", sha256=sha256(self.first.archive).hexdigest(),
                      publisher=sha256(self.author.public).hexdigest(), featured=True)
        before, = self.view(reviews=[review])["entries"]
        self.assertTrue(before["reviewed"] and before["featured"])
        self.assertFalse({"granted", "official", "permissions"} & before["entry"].keys())
        for field, value in (("id", "another"), ("repository", "other/reader"), ("version", "0.0.2"),
                             ("sha256", "f" * 64), ("publisher", "f" * 64)):
            with self.subTest(field=field):
                row, = self.view(reviews=[dict(review, **{field: value})])["entries"]
                self.assertFalse(row["reviewed"] or row["featured"])
        with self.assertRaisesRegex(topics.Incomplete, "duplicate_review"):
            self.view(reviews=[review, dict(review, featured=False)])
        for number in (2, 3):
            update = self.author.capture(version=f"0.0.{number}", permissions=["ui_theme", "read_state"])
            self.record(2000 + number, {1: update})
            changed = self.stage()
            self.assertIn((1, "release_changed"), changed.preview.new_findings)
            self.refresh()
            after, = self.view(reviews=[review])["entries"]
            self.assertFalse(after["reviewed"] or after["featured"])
        self.record(2004, {1: update})
        self.assertEqual(self.scan().preview.new_findings, ())

    def test_real_files_interrupted_publication_retains_signed_pointer_and_unwritable_cache_is_not_replaced(self):
        old = self.stage()
        self.refresh()
        self.record(2001, {1: self.author.capture(version="0.0.2")})
        replace_file = catalog.os.replace

        def refuse_pointer(source, target):
            if target.name == "current.json":
                raise PermissionError()
            replace_file(source, target)

        with patch.object(catalog.os, "replace", side_effect=refuse_pointer), self.assertRaises(PermissionError):
            self.stage()
        self.assertEqual(self.refresh().digest, old.digest)
        updated = self.stage()
        with patch.object(catalog.os, "replace", side_effect=refuse_pointer), self.assertRaises(PermissionError):
            self.refresh()
        self.assertEqual(self.view()["snapshot_sha256"], old.digest)
        self.assertEqual(self.refresh().digest, updated.digest)
        self.assertEqual(self.view()["snapshot_sha256"], updated.digest)

    def test_signed_old_cdn_response_corrupt_page_and_incomplete_scan_never_erase_or_refresh_last_good_result(self):
        old = self.stage()
        pointer = self.directory / "current.json"
        old_pointer = pointer.read_bytes()
        self.refresh()
        self.record(2001, {1: self.author.capture(version="0.0.3", name="New title")})
        new = self.stage()
        new_pointer = pointer.read_bytes()
        self.refresh()
        pointer.write_bytes(old_pointer)
        with self.assertRaisesRegex(topics.Incomplete, "stale_snapshot"):
            self.refresh()
        pointer.write_bytes(new_pointer)
        page = self.directory / new.header["pages"][0]
        self.assertNotEqual(old.preview.pages, new.preview.pages)
        page.write_bytes(old.preview.pages[0])
        with self.assertRaisesRegex(topics.Incomplete, "object_mismatch"):
            self.refresh()
        self.assertEqual(self.view()["snapshot_sha256"], new.digest)
        page.write_bytes(new.preview.pages[0])
        self.record(2002, {1: self.first})
        (self.capture / "releases/1/package.irisplugin").unlink()
        with self.assertRaises(topics.Incomplete):
            self.scan()
        (self.capture / "pages/0-1024-1.json").write_bytes(b'{"message":"rate limited"}')
        with self.assertRaisesRegex(topics.Incomplete, "incomplete_search"):
            self.scan()
        pointer.unlink()
        with self.assertRaises(topics.Incomplete):
            self.refresh()
        retained = self.view(2310)
        self.assertEqual((retained["status"], retained["observed_at"]), ("unverified", 2001))
        self.assertEqual(retained["entries"][0]["version"], "0.0.3")
        self.assertFalse(retained["complete"])

    def test_offline_denial_outlives_a_restart_an_old_policy_and_an_interrupted_update(self):
        second = self.author.capture(2, pid="second.reader")
        self.record(2000, {1: self.first, 2: second})
        self.stage()
        self.refresh()
        self.assertEqual(len(self.view()["entries"]), 2)
        old_denials = self.policy["revocations"]
        self.policy["revocations"] = dict(old_denials, versions={PID: ["0.0.1"]})
        pointer = self.directory / "current.json"
        old = pointer.read_bytes()
        pointer.unlink()
        with self.assertRaises(topics.Incomplete):
            self.refresh()
        self.policy["revocations"] = old_denials
        pointer.write_bytes(old)
        self.refresh()
        self.assertEqual([row["entry"]["id"] for row in self.view()["entries"]], ["second.reader"])
        self.policy["revocations"] = dict(old_denials, repositories=["author/reader-2"])
        self.assertFalse(self.view()["entries"])
        self.policy["revocations"] = old_denials
        self.assertFalse(self.view()["entries"])
        invalid = b'{"publishers":false,"repositories":[],"versions":{}}'
        (self.cache / "denials.json").write_bytes(invalid)
        with self.assertRaises(ValueError):
            self.refresh()
        self.assertEqual((self.cache / "denials.json").read_bytes(), invalid)
        (self.cache / "denials.json").unlink()
        for action in (self.refresh, self.view):
            with self.assertRaisesRegex(topics.Incomplete, "missing_denials"):
                action()
            self.assertFalse((self.cache / "denials.json").exists())

    def test_new_authenticated_denials_survive_a_missing_page_without_accepting_its_snapshot(self):
        items = {1: self.first, 2: self.author.capture(2, pid="second.reader")}
        self.record(2000, items)
        old = self.stage()
        self.refresh()
        self.record(2001, items)
        denial = dict(self.policy["revocations"], versions={PID: ["0.0.1"]})
        with patch.dict(self.policy, revocations=denial):
            newer = self.stage()
        (self.directory / newer.header["pages"][0]).unlink()
        pointer = self.directory / "current.json"
        valid = pointer.read_bytes()
        pointer.write_bytes(topics.encode(dict(json.loads(valid), signature="0" * 128)))
        with self.assertRaisesRegex(topics.Incomplete, "unapproved_snapshot"):
            self.refresh()
        self.assertEqual(len(self.view()["entries"]), 2)
        pointer.write_bytes(valid)
        with self.assertRaisesRegex(topics.Incomplete, "unavailable_file"):
            self.refresh()
        retained = self.view()
        self.assertEqual(retained["snapshot_sha256"], old.digest)
        self.assertEqual([row["entry"]["id"] for row in retained["entries"]], ["second.reader"])

    def test_bad_optional_review_input_does_not_suppress_local_denials(self):
        self.stage()
        denied = dict(self.policy["revocations"], versions={PID: ["0.0.1"]})
        self.policy_path.write_bytes(topics.encode(dict(self.settings, revocations=denied)))
        bad = self.root / "bad.json"
        bad.write_bytes(b'{"incomplete":')
        for command in ("show", "refresh"):
            with self.subTest(command=command):
                self.cache = self.root / command
                self.refresh()
                args = [command, "--cache", str(self.cache), "--policy", str(self.policy_path), "--reviews", str(bad)]
                if command == "refresh":
                    args.extend(["--directory", str(self.directory)])
                with redirect_stdout(io.StringIO()), patch.object(catalog.time, "time", return_value=2010):
                    self.assertEqual(catalog.main(args, openssl=self.openssl), 1)
                self.assertFalse(self.view()["entries"])

    def test_lost_author_or_license_binding_retains_rows_without_endorsing_or_refreshing_them(self):
        old = self.stage()
        self.refresh()
        self.record(2001, {1: self.first})
        self.stage()
        review = dict(id=PID, repository="author/reader-1", version="0.0.1", featured=True,
                      publisher=sha256(self.author.public).hexdigest(), sha256=sha256(self.first.archive).hexdigest())
        for change in (dict(keys={}), dict(keys={(1, "author/reader-1"): bytes(32)}), dict(licenses={})):
            with self.subTest(change=change), patch.dict(self.policy, change):
                with self.assertRaisesRegex(topics.Incomplete, "unverified_source"):
                    self.refresh()
                retained = self.view(reviews=[review])
                self.assertEqual(retained["snapshot_sha256"], old.digest)
                self.assertEqual(retained["status"], "unverified")
                row, = retained["entries"]
                self.assertFalse(row["reviewed"] or row["featured"])
        self.assertTrue(self.view(reviews=[review])["entries"][0]["featured"])

    def test_local_denials_survive_empty_cache_and_an_unreadable_current_snapshot(self):
        self.stage()
        denial = dict(self.policy["revocations"], versions={PID: ["0.0.1"]})
        for action in (self.refresh, self.view):
            for broken in (False, True):
                with self.subTest(action=action.__name__, broken=broken):
                    self.cache = self.root / f"{action.__name__}-{broken}"
                    pointer = self.cache / "current.json"
                    if broken:
                        self.refresh()
                        original = pointer.read_bytes()
                        pointer.write_bytes(b'{"index":')
                    with patch.dict(self.policy, revocations=denial):
                        if broken:
                            with self.assertRaises(ValueError):
                                action()
                            self.assertEqual(pointer.read_bytes(), b'{"index":')
                            pointer.write_bytes(original)
                        elif action == self.view:
                            self.assertEqual(action()["status"], "unavailable")
                        else:
                            with patch.object(catalog, "verify", side_effect=topics.Incomplete("unavailable")):
                                with self.assertRaises(topics.Incomplete):
                                    action()
                    self.refresh()
                    self.assertFalse(self.view()["entries"])

    def test_history_survives_delisting_quarantine_incremental_overlap_and_missing_full_coverage(self):
        with self.assertRaisesRegex(topics.Incomplete, "missing_baseline"):
            self.record(2000, {1: self.first}, incremental=True)
            self.scan()
        self.record(2000, {1: self.first})
        self.stage()
        self.record(2001, {2: self.author.capture(2, pid="second.reader")}, first=2, stop=3, incremental=True)
        incremental = self.stage()
        self.assertEqual(len(incremental.preview.audit), 2)
        self.assertEqual(incremental.header["valid_until"], 2300)
        self.record(2002, {}, first=2, stop=3)
        with self.assertRaisesRegex(topics.Incomplete, "shrinking_coverage"):
            self.scan()
        self.record(2002, {})
        self.assertEqual(self.stage().preview.pages, ())
        self.record(2003, {1: self.author.capture(name="Repacked"), 2: self.author.capture(2)})
        quarantined = self.stage()
        self.assertEqual(quarantined.preview.pages, ())
        self.assertIn((1, "replaced_version"), quarantined.preview.findings)
        self.assertIn((2, "source_changed"), quarantined.preview.findings)
        self.record(2004, {1: self.author.capture(name="Repacked"), 2: self.author.capture(2)})
        self.assertFalse(self.scan().preview.new_findings)

    def test_scan_and_stage_failure_fallback_retains_historical_snapshot_revocations(self):
        second = self.author.capture(2, pid="second.reader")
        self.record(2000, {1: self.first, 2: second})
        staged = self.stage()
        revoked_header = dict(
            staged.header,
            revocations=dict(self.policy["revocations"], versions={PID: ["0.0.1"]}),
        )
        revoked_snapshot = catalog.Snapshot(revoked_header, staged.preview)
        sig = self.authority.sign(revoked_snapshot.statement)
        catalog.switch(self.directory, revoked_snapshot, sig, self.policy, self.openssl)

        # Corrupt capture so both `scan` and `stage` enter the INVALID fallback branch
        # with a static policy that no longer repeats the historical revocation.
        (self.capture / "capture.json").write_bytes(b"{broken")
        bad_sig = self.root / "bad.sig"
        bad_sig.write_bytes(b"\x00" * 64)

        for argv in (
            ["scan", "--policy", str(self.policy_path), "--directory", str(self.directory), "--capture", str(self.capture)],
            ["stage", "--policy", str(self.policy_path), "--directory", str(self.directory), "--capture", str(self.capture), "--signature", str(bad_sig)],
        ):
            with self.subTest(command=argv[0]):
                with redirect_stdout(io.StringIO()) as output, patch.object(catalog.time, "time", return_value=2010):
                    self.assertEqual(catalog.main(argv, openssl=self.openssl), 1)
                result = json.loads(output.getvalue())
                self.assertEqual(result["status"], "unverified")
                self.assertEqual(result["snapshot_sha256"], revoked_snapshot.digest)
                self.assertEqual([row["entry"]["id"] for row in result["entries"]], ["second.reader"])


if __name__ == "__main__":
    unittest.main()
