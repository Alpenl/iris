"""Offline GitHub responses for publication, interrupted retries and anonymous readback."""

import contextlib
import copy
import hashlib
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch
import urllib.error
import urllib.request
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parent / "release"))
import publish_release as publish


def digest(data):
    return hashlib.sha256(data).hexdigest()


def signature(raw):
    # Deterministic substitute for the separately tested OpenSSL verifier.
    return digest(b"fixture" + raw).encode()


class PublishTests(unittest.TestCase):
    def setUp(self):
        self.directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.release = publish.Release("owner/iris", "0.0.7", "a" * 40)
        self.notes = "## Iris v0.0.7\n\nChanges"
        self.info, self.payloads, self.writes, self.other = None, {}, [], []
        self.tag_sha = self.release.sha
        self.interrupt, self.latest_reads, self.latest_override = None, [], {}
        self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        self.enterContext(patch.dict(os.environ, {"GH_TOKEN": "offline"}))
        self.enterContext(patch.object(publish.urllib.request, "build_opener", return_value=self))
        self.enterContext(patch.object(publish.sign, "verify_manifest_signature",
                                       side_effect=lambda raw, sig, keys, _: bool(keys) and sig == signature(raw)))
        self.prepare()

    def prepare(self):
        r = self.release
        binaries = []
        for name, platform in r.zips.items():
            receipt = ""
            for src in sorted(publish.source_names(r.version, platform)):
                (self.directory / src).write_bytes(src.encode())
                receipt += f"{digest(src.encode())}  {src}\n"
            win = platform.startswith("windows")
            root = "Iris" if win else "Iris.app/Contents/Resources"
            with zipfile.ZipFile(self.directory / name, "w") as archive:
                archive.writestr(f"{root}/compliance/CORRESPONDING-SOURCE.txt", receipt)
            installer = name[:-4] + ("-setup.exe" if win else ".dmg")
            (self.directory / installer).write_bytes(installer.encode())
            binaries.extend([name, installer])
        self.delta = "Iris-0.0.6-to-0.0.7-macos-arm64.delta.zip"
        (self.directory / self.delta).write_bytes(b"delta")

        def entry(name):
            data = (self.directory / name).read_bytes()
            return dict(name=name, url=r.url + name, sha256=digest(data), size=len(data))

        self.doc = dict(schema=1, version=r.version, tag=r.tag, html_url=f"{r.base}/tag/{r.tag}",
                        notes=self.notes, assets=[entry(name) for name in binaries], deltas=[
                            dict(**entry(self.delta), platform="macos-arm64", from_version="0.0.6",
                                 target_kind="mac_app_zip", target_tree_sha256="c" * 64)])
        self.sign()

    def sign(self):
        raw = json.dumps(self.doc).encode()
        (self.directory / "latest.json").write_bytes(raw)
        (self.directory / "latest.json.sig").write_bytes(signature(raw))

    def sums(self):
        return "".join(f"{digest(file.read_bytes())}  {file.name}\n" for file in self.directory.iterdir()
                       if file.name not in publish.PAIR)

    def subjects(self):
        return [dict(name=file.name, digest=dict(sha256=digest(file.read_bytes()))) for file in self.directory.iterdir()]

    def run_publish(self, subjects=None):
        statement = dict(subject=self.subjects() if subjects is None else subjects)
        self.release.publish(self.directory, self.notes, self.sums(), [dict(verificationResult=dict(statement=statement))])

    def test_provenance_subjects_are_validated_before_attestation(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (root / "sums").write_text(self.sums(), encoding="utf-8")
        (root / "notes").write_text(self.notes, encoding="utf-8")
        args = ["subjects", "--repo", self.release.repo, "--version", self.release.version, "--sha", self.release.sha,
                "--assets-dir", str(self.directory), "--sums-file", str(root / "sums"), "--notes-file", str(root / "notes")]
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            self.assertEqual(publish.main(args), 0)
        self.assertCountEqual(output.getvalue().splitlines(),
                              [f"{s['digest']['sha256']}  {s['name']}" for s in self.subjects()])
        (self.directory / ".extra").write_bytes(b"unlisted")
        with contextlib.redirect_stdout(io.StringIO()) as output, contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(publish.main(args), 1)
        self.assertEqual(output.getvalue(), "")
        self.assertEqual(self.writes, [])

    def test_verified_subjects_must_match_every_staged_file_before_any_write(self):
        subjects = self.subjects()
        for invalid in (subjects[:-1], subjects + subjects[:1], subjects[1:] + subjects[1:2]):
            with self.assertRaisesRegex(ValueError, "Provenance subjects"):
                self.run_publish(invalid)
        for subject in subjects:
            with patch.dict(subject["digest"], sha256="0" * 64), self.assertRaisesRegex(ValueError, "Provenance subjects"):
                self.run_publish(subjects)
        self.assertEqual(self.writes, [])

    def open(self, req, timeout):
        self.assertGreater(timeout, 0)
        url = req.full_url
        method = req.get_method()
        r = self.release
        auth = req.has_header("Authorization")
        api = "https://api.github.com/" + r.path
        uploads = "https://uploads.github.com/" + r.path + "/7/assets?name="

        def reply(info):
            return io.BytesIO(json.dumps(info).encode())

        if method != "GET":
            self.assertTrue(auth)
            self.assertEqual(req.get_header("Authorization"), "Bearer offline")
            self.assertNotIn("offline", url)
            if method == "POST" and url == api:
                self.assertIsNone(self.info)
                self.info = dict(json.loads(req.data), assets=[], id=7, html_url=f"{r.base}/tag/{r.tag}")
                self.assertIs(self.info["draft"], True)
                self.assertEqual(self.info["target_commitish"], r.sha)
                self.writes.append("draft")
                return reply(self.info)
            if method == "POST" and url.startswith(uploads):
                name = url.removeprefix(uploads)
                self.assertNotIn(name, self.payloads, "Attempted to replace a release asset")
                if self.interrupt == len(self.payloads):
                    raise urllib.error.HTTPError(url, 502, "interrupted", {}, None)
                data = req.data.read()
                self.assertEqual(int(req.get_header("Content-length")), len(data))
                self.payloads[name] = data
                meta = dict(name=name, digest="sha256:" + digest(data), size=len(data),
                            state="uploaded", browser_download_url=r.url + name)
                self.info["assets"].append(meta)
                self.writes.append(name)
                return reply(meta)
            self.assertEqual((method, url), ("PATCH", api + "/7"))
            self.assertTrue(self.info["draft"], "Published release edited")
            self.assertEqual(set(self.payloads), {p.name for p in self.directory.iterdir()})
            self.info.update(json.loads(req.data), published_at="2026-12-01T00:00:00Z")
            self.writes.append("publish")
            return reply(self.info)
        if url == f"https://api.github.com/repos/{r.repo}/git/ref/tags/{r.tag}":
            return reply({"ref": f"refs/tags/{r.tag}", "object": {"type": "commit", "sha": self.tag_sha}})
        if url == api + "?per_page=100&page=1":
            self.assertTrue(auth)
            return reply(self.other + ([self.info] if self.info else []))
        self.assertFalse(auth, "Public readback used credentials")
        self.assertFalse(self.info["draft"])
        if url == api + "/tags/" + r.tag:
            return reply(self.info)
        if url == api + "/latest":
            return reply(self.other[0] if self.other else self.info)
        if url.startswith(r.base + "/latest/download/"):
            name = url.rsplit("/", 1)[1]
            self.latest_reads.append(name)
            return io.BytesIO(self.latest_override.get(name, self.payloads[name]))
        self.assertTrue(url.startswith(r.url))
        return io.BytesIO(self.payloads[url.removeprefix(r.url)])

    def published(self):
        self.run_publish()
        self.writes.clear()
        self.latest_reads.clear()

    def remove(self, name):
        self.info["assets"] = [a for a in self.info["assets"] if a["name"] != name]
        self.payloads.pop(name)

    def test_draft_then_publish_once_and_identical_retry_is_read_only(self):
        self.run_publish()
        self.assertEqual(self.writes, ["draft", *sorted(self.payloads), "publish"])
        self.assertEqual(self.info["body"], self.notes)
        self.assertEqual(self.info["make_latest"], "true")
        self.assertEqual(self.latest_reads, list(publish.PAIR))
        self.writes.clear()
        self.info.update(target_commitish="main", body=self.notes.replace("\n", "\r\n"))
        self.run_publish()
        self.assertEqual(self.writes, [])

    def test_interrupted_draft_resumes_only_missing_uploads(self):
        self.interrupt = 3
        with self.assertRaisesRegex(ValueError, "HTTP 502"):
            self.run_publish()
        self.assertTrue(self.info["draft"])
        existing = set(self.payloads)
        self.writes.clear()
        self.interrupt = None
        self.run_publish()
        self.assertEqual(self.writes, [*sorted(self.payloads.keys() - existing), "publish"])

    def test_even_empty_draft_rejects_a_different_build(self):
        self.interrupt = 0
        with self.assertRaisesRegex(ValueError, "HTTP 502"):
            self.run_publish()
        self.doc["deltas"] = []
        (self.directory / self.delta).unlink()
        self.sign()
        self.interrupt = None
        with self.assertRaisesRegex(ValueError, "conflicts"):
            self.run_publish()
        self.assertEqual(self.writes, ["draft"])

    def test_published_release_can_only_fill_proven_gaps(self):
        self.published()
        names = [min(self.release.sources), min(self.release.zips), self.delta]
        for name in names:
            self.remove(name)
        self.run_publish()
        self.assertEqual(self.writes, sorted(names))

    def test_changed_local_file_after_preflight_is_never_uploaded(self):
        self.published()
        self.remove(self.delta)
        audit = self.release.audit

        def change(*args, **kwargs):
            result = audit(*args, **kwargs)
            (self.directory / self.delta).write_bytes(b"changed")
            return result

        with patch.object(self.release, "audit", side_effect=change), self.assertRaisesRegex(ValueError, "changed"):
            self.run_publish()
        self.assertEqual(self.writes, [])

    def test_published_release_missing_signed_proof_refuses_repair(self):
        self.published()
        self.remove("latest.json.sig")
        with self.assertRaisesRegex(ValueError, "Missing"):
            self.run_publish()
        self.assertEqual(self.writes, [])

    def test_published_conflicts_block_all_writes_including_other_missing_files(self):
        self.published()
        self.remove(self.delta)
        saved = copy.deepcopy(self.info)
        for key, value in [("digest", None), ("digest", "sha256:" + "0" * 64), ("size", True),
                           ("size", 123456), ("state", "starter"), ("browser_download_url", "https://invalid")]:
            with self.subTest(key=key, value=value):
                self.info = copy.deepcopy(saved)
                self.info["assets"][0][key] = value
                with self.assertRaises(ValueError):
                    self.run_publish()
        for key, value in [("name", "other"), ("body", "new"), ("target_commitish", "b" * 40),
                           ("html_url", "https://invalid"), ("prerelease", True), ("draft", None),
                           ("assets", saved["assets"] * 2),
                           ("assets", [*saved["assets"], dict(saved["assets"][0], name="extra",
                                                            browser_download_url=self.release.url + "extra")])]:
            with self.subTest(key=key):
                self.info = dict(saved, **{key: value})
                with self.assertRaises(ValueError):
                    self.run_publish()
        self.assertEqual(self.writes, [])

    def test_duplicates_tag_move_and_network_failure_never_imply_absence(self):
        self.tag_sha = "0" * 40
        with self.assertRaisesRegex(ValueError, "points"):
            self.run_publish()
        self.tag_sha = self.release.sha
        with patch.object(self, "open", side_effect=urllib.error.HTTPError("api", 403, "denied", {}, None)):
            with self.assertRaisesRegex(ValueError, "HTTP 403"):
                self.run_publish()
        self.published()
        self.other = [self.info]
        with self.assertRaisesRegex(ValueError, "Ambiguous"):
            self.run_publish()
        self.assertEqual(self.writes, [])

    def test_tag_move_after_upload_prevents_publication(self):
        original = self.open

        def move(req, timeout):
            if self.payloads and req.full_url.endswith("?per_page=100&page=1"):
                self.tag_sha = "1" * 40
            return original(req, timeout)

        with patch.object(self, "open", side_effect=move), self.assertRaisesRegex(ValueError, "points"):
            self.run_publish()
        self.assertTrue(self.info["draft"])
        self.assertNotIn("publish", self.writes)

    def test_asset_list_change_during_anonymous_readback_blocks_repair(self):
        self.published()
        self.remove(self.delta)
        original = self.open
        reads = []

        def change(req, timeout):
            if req.full_url.endswith("/tags/" + self.release.tag) and "/releases/" in req.full_url:
                if reads:
                    self.info["assets"].pop()
                reads.append(req.full_url)
            return original(req, timeout)

        with patch.object(self, "open", side_effect=change), self.assertRaisesRegex(ValueError, "changed"):
            self.run_publish()
        self.assertEqual(self.writes, [])

    def test_credentials_cannot_follow_redirects_or_appear_in_transport_diagnostics(self):
        req = urllib.request.Request("https://api.github.com/repos/owner/iris/releases")
        req.add_unredirected_header("Authorization", "Bearer offline")
        with self.assertRaisesRegex(ValueError, "redirect"):
            publish.ReleaseRedirect().redirect_request(req, None, 302, "", {}, "https://github.com/")
        errors = io.StringIO()
        r = self.release
        with contextlib.redirect_stderr(errors), patch.object(self, "open", side_effect=ValueError("Bearer offline")):
            self.assertEqual(publish.main(["audit", "--repo", r.repo, "--version", r.version, "--sha", r.sha]), 1)
        self.assertNotIn("offline", errors.getvalue())

    def test_workflow_passes_resolved_sha_without_replacement_commands(self):
        workflow = Path(__file__).resolve().parents[1] / ".github/workflows/release-build.yml"
        step = workflow.read_text(encoding="utf-8").split("- name: Publish GitHub release", 1)[1]
        self.assertIn("publish_release.py publish", step)
        self.assertIn("RELEASE_SHA: ${{ needs.resolve.outputs.sha }}", step)
        self.assertIn('--sha "$RELEASE_SHA"', step)
        self.assertNotIn("--clobber", step)
        self.assertNotIn("gh release", step)

    def test_source_substitution_with_new_sums_is_rejected(self):
        (self.directory / min(self.release.sources)).write_bytes(b"substitute")
        with self.assertRaisesRegex(ValueError, "Source digests"):
            self.run_publish()
        self.assertEqual(self.writes, [])

    def test_staged_allowlist_and_signed_urls(self):
        extra = self.directory / ".hidden"
        extra.write_bytes(b"unexpected")
        with self.assertRaisesRegex(ValueError, "Unexpected or missing"):
            self.run_publish()
        extra.unlink()
        self.doc["deltas"][0]["url"] = "https://invalid"
        self.sign()
        with self.assertRaisesRegex(ValueError, "Manifest mismatch"):
            self.run_publish()
        self.assertEqual(self.writes, [])

    def test_historical_audit_without_token_and_old_tag_never_promoted(self):
        self.other = [dict(id=8, tag_name="v0.0.8", draft=False, prerelease=False)]
        self.published()
        self.assertEqual(self.info["make_latest"], "false")
        self.run_publish()
        os.environ.pop("GH_TOKEN")
        r = self.release
        self.assertEqual(publish.main(["audit", "--repo", r.repo, "--version", r.version, "--sha", r.sha]), 0)
        self.assertEqual(self.writes, [])
        self.assertEqual(self.latest_reads, [])

    def test_public_bytes_and_latest_aliases_are_verified_without_credentials(self):
        self.published()
        os.environ.pop("GH_TOKEN")
        for name in ["latest.json", "latest.json.sig", self.delta, min(self.release.sources), min(self.release.zips)]:
            with self.subTest(name=name), patch.dict(self.payloads, {name: b"x" * len(self.payloads[name])}):
                with self.assertRaisesRegex(ValueError, "Download differs"):
                    self.release.audit()
        self.latest_override["latest.json.sig"] = b"stale"
        with self.assertRaisesRegex(ValueError, "Download differs"):
            self.release.audit()
        self.assertEqual(self.writes, [])

    def test_invalid_signature_even_if_api_digest_matches(self):
        self.published()
        self.payloads["latest.json.sig"] = b"x" * 64
        sig = next(a for a in self.info["assets"] if a["name"] == "latest.json.sig")
        sig["digest"] = "sha256:" + digest(self.payloads["latest.json.sig"])
        with self.assertRaisesRegex(ValueError, "Invalid manifest signature"):
            self.release.audit()
        self.assertEqual(self.writes, [])


if __name__ == "__main__":
    unittest.main()
