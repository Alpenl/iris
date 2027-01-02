"""Tests for Next-dedicated 7-artifact candidate qualification, manifest verification, and site preview handoff."""

from __future__ import annotations

import contextlib
from copy import deepcopy
import hashlib
import io
import json
from pathlib import Path
import plistlib
import runpy
import struct
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [
    str(ROOT / "scripts/release"),
    str(ROOT / "scripts"),
    str(ROOT / "tests/probes/site"),
]

import iris_tasks
import next_candidate as candidate
import next_install as install
import redelivery
import preview as site_preview
import site_delivery
from test_next_install import header, native_container, windows_image

GATE = runpy.run_path(str(ROOT / "scripts/release/check-release-gate.py"))
PREVIEW_CHECKS = runpy.run_path(str(ROOT / "scripts/preview-next-checks.py"))

COMMIT = "b" * 40
RUN_ID = 7777
ATTEMPT = 2
VERSION = "0.0.67"
BUILD = 3
REPO = "alpenl-next/iris-next"
TAG = "next-v0.0.67-rc1"


def _desktop_zip(target, *, channel="stable", commit=COMMIT, version=VERSION, build=BUILD):
    """Inert native headers, real Next metadata and ZIP layout. Never launch any member."""
    windows = target.startswith("windows")
    item = install.identity(target, "windows-zip" if windows else "macos-app", channel)
    metadata = dict(schema=1, identity=item, version=version, build=build, commit=commit)
    worker = windows_image("KERNEL32.dll") if windows else header(target) + b"worker"
    files = {item["executable"]: (header(target), True)}
    if windows:
        files["libmpv-2.dll"] = (windows_image(dll=True), False)
    files["iris-pdf-worker.exe" if windows else "Contents/MacOS/iris-pdf-worker"] = worker, True
    files["iris-pdf-worker.sha256" if windows else "Contents/Resources/iris-pdf-worker.sha256"] = (
        (hashlib.sha256(worker).hexdigest() + "\n").encode(), False)
    inputs = install.encode(dict(metadata, files={k: install.record(*v) for k, v in files.items()}))
    additions, _ = install.generated(metadata, hashlib.sha256(inputs).hexdigest(), install._small)
    files.update(additions)
    rows = []
    output = io.BytesIO()
    with zipfile.ZipFile(output, "w") as archive:
        for path, (data, executable) in sorted(files.items()):
            entry = zipfile.ZipInfo(item["root"] + "/" + path)
            entry.create_system = 3
            entry.external_attr = (0o100755 if executable else 0o100644) << 16
            archive.writestr(entry, data)
            rows.append(dict(path=path, op="copy", size=len(data), sha256=hashlib.sha256(data).hexdigest()))
    return output.getvalue(), rows


def _sources(folder, names):
    vendor = b'[package]\nname="dummy"\nversion="1.0.0"\n'
    checksum = "d" * 64
    lock = (b'[[package]]\nname="dummy"\nversion="1.0.0"\n'
            b'source="registry+https://github.com/rust-lang/crates.io-index"\n'
            + f'checksum="{checksum}"\n'.encode())
    media = b'{"schema":1}'
    recipe = b"# test recipe"
    data = {
        "iris-source": {"Cargo.toml": f'[workspace.package]\nversion="{VERSION}"\n'.encode(),
                        "Cargo.lock": lock, "rust-toolchain.toml": b'[toolchain]\nchannel="stable"',
                        "LICENSE-MIT": b"fixture", "scripts/release/sources.lock.json": media,
                        "scripts/release/build-media.py": recipe},
        "rust-source": {"dummy-1.0.0/Cargo.toml": vendor, "dummy-1.0.0/.cargo-checksum.json": json.dumps(
            dict(package=checksum, files={"Cargo.toml": hashlib.sha256(vendor).hexdigest()})).encode()},
        "media-source": {"build-evidence/sources.lock.json": media, "iris-build-recipes/build-media.py": recipe},
    }
    for role, name in names.items():
        with tarfile.open(folder / name, "w:gz") as archive:
            for path, body in data[role].items():
                member = tarfile.TarInfo(path)
                member.size = len(body)
                archive.addfile(member, io.BytesIO(body))


def _run_record(**updates):
    row = {
        "id": RUN_ID,
        "run_attempt": ATTEMPT,
        "event": "push",
        "head_branch": "main",
        "repository": {"full_name": "Alpenl/iris"},
        "head_repository": {"full_name": "Alpenl/iris"},
        "path": ".github/workflows/check.yml",
        "head_sha": COMMIT,
        "status": "completed",
        "conclusion": "success",
        "html_url": f"https://github.com/Alpenl/iris/actions/runs/{RUN_ID}",
    }
    row.update(updates)
    return row


def _job_records():
    rows = []
    for idx, (name, steps) in enumerate(GATE["NEXT_REQUIRED_STEPS"].items(), 1):
        job = {
            "id": idx,
            "name": name,
            "run_id": RUN_ID,
            "run_attempt": ATTEMPT,
            "head_sha": COMMIT,
            "head_branch": "main",
            "workflow_name": "Build pinned media SDK" if name == "windows-media / build" else "Checks",
            "status": "completed",
            "conclusion": "skipped" if name == "advisories" else "success",
            "steps": [
                {"name": step, "status": "completed", "conclusion": "success"}
                for step in steps
            ],
        }
        if name in GATE["NEXT_DESKTOP_RUNNERS"]:
            job["labels"] = [GATE["NEXT_DESKTOP_RUNNERS"][name]]
        rows.append(job)
    return rows


def _snapshots():
    runs = {"total_count": 1, "workflow_runs": [_run_record()]}
    jobs_list = _job_records()
    jobs = {"total_count": len(jobs_list), "jobs": jobs_list}
    return runs, jobs


def _synthetic_coverage_digest():
    """Exercise iris_tasks.coverage_digest on a complete synthetic register."""
    pages = [
        (ROOT / "docs" / f"{name}.md").read_text(encoding="utf-8")
        for name in ("FEATURES", "TASKS", "ACCEPTANCE")
    ]
    _, records = iris_tasks.read_registers(*pages)
    # Mark every non-independent desktop task complete with a deterministic synthetic receipt link.
    completed = {}
    for key, row in records.items():
        copy = dict(row)
        if key not in iris_tasks.INDEPENDENT and not key.startswith("M5-"):
            copy["status"] = "通过"
            copy["evidence_links"] = [f"records/{key}/" + hashlib.sha256(key.encode()).hexdigest() + ".json"]
        completed[key] = copy
    return iris_tasks.coverage_digest(completed, enabled=(), stage="M5-1e")


class NextCandidateGateTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.stage = self.root / "candidate"
        self.stage.mkdir()
        self.runs, self.jobs = _snapshots()
        self.coverage = _synthetic_coverage_digest()

    def _populate_stage(self, *, omit_role: str | None = None, include_delta: bool = True):
        desktop = redelivery._packages(VERSION, BUILD)
        entries = {}
        for role, name in sorted(desktop.items()):
            if role == omit_role:
                continue
            if role.endswith("-zip"):
                target = role.removesuffix("-zip").replace("x64", "x86_64")
                body, entries[target] = _desktop_zip(target)
            else:
                body = native_container(role)
            (self.stage / name).write_bytes(body)
        sources = {
            "iris-source": f"IrisNext-{VERSION}-b{BUILD}.iris-corresponding-source.tar.gz",
            "rust-source": f"IrisNext-{VERSION}-b{BUILD}.rust-corresponding-source.tar.gz",
            "media-source": f"IrisNext-{VERSION}-b{BUILD}.corresponding-source.tar.gz",
        }
        _sources(self.stage, sources)
        deltas = []
        if include_delta:
            delta_name = f"IrisNext-0.0.66-to-{VERSION}-macos-arm64.delta.zip"
            changes = entries["macos-arm64"]
            tree = "".join(f'F\t{r["path"]}\t{r["size"]}\t{r["sha256"]}\n' for r in changes)
            with zipfile.ZipFile(self.stage / delta_name, "w") as archive:
                archive.writestr("delta-manifest.json", json.dumps(dict(
                    schema=1, platform="macos-arm64", from_version="0.0.66", to_version=VERSION,
                    root_dir="Iris Next.app", entries=changes, deleted=[])))
            deltas.append({
                "name": delta_name,
                "platform": "macos-arm64",
                "from_version": "0.0.66",
                "target_kind": "mac_app_zip",
                "target_tree_sha256": hashlib.sha256(tree.encode()).hexdigest(),
            })
        return desktop, sources, deltas

    def build(self, sources, deltas, **overrides):
        args = dict(version=VERSION, build=BUILD, commit=COMMIT, repository=REPO, tag=TAG,
                    runs_snapshot=self.runs, jobs_snapshot=self.jobs, run_id=RUN_ID,
                    coverage_sha256=self.coverage, source_files=sources, deltas=deltas)
        return candidate.build_candidate(self.stage, **(args | overrides))

    def test_payload_headers_metadata_and_corresponding_sources_are_checked_before_writing(self):
        desktop, sources, deltas = self._populate_stage()
        for role, name in (desktop | sources | {"delta": deltas[0]["name"]}).items():
            path = self.stage / name
            original = path.read_bytes()
            path.write_bytes(f"label-only file {role}".encode())
            with self.subTest(role=role):
                with self.assertRaises(ValueError):
                    self.build(sources, deltas)
                self.assertFalse((self.stage / candidate.MANIFEST_FILENAME).exists())
                self.assertFalse((self.stage / candidate.SUMS_FILENAME).exists())
            path.write_bytes(original)
        target = self.stage / desktop["macos-x64-zip"]
        for changes in (dict(channel="preview"), dict(commit="a" * 40), dict(build=1), dict(channel="dev")):
            target.write_bytes(_desktop_zip("macos-x86_64", **changes)[0])
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.build(sources, deltas)

    def test_metadata_cannot_overwrite_a_prior_build_or_an_input_alias(self):
        desktop, sources, deltas = self._populate_stage()
        for name in (candidate.SUMS_FILENAME, candidate.MANIFEST_FILENAME):
            target = self.stage / name
            for link in (False, True):
                original = self.root / "retained"
                original.write_bytes(b"keep")
                if link:
                    target.hardlink_to(original)
                else:
                    target.write_bytes(b"keep")
                with self.subTest(name=name, linked=link):
                    with self.assertRaises(ValueError):
                        self.build(sources, deltas)
                    self.assertEqual(original.read_bytes(), b"keep")
                    self.assertEqual(target.read_bytes(), b"keep")
                    self.assertEqual({p.name for p in self.stage.iterdir()},
                                     set(desktop.values()) | set(sources.values()) | {name, deltas[0]["name"]})
                target.unlink()
        swapped = (self.stage / sources["rust-source"])
        swapped.rename(self.stage / candidate.SUMS_FILENAME)
        with self.assertRaises(ValueError):
            self.build(sources | {"rust-source": candidate.SUMS_FILENAME}, deltas)

    def test_unbound_zip_members_and_missing_or_swapped_delta_payloads_fail(self):
        desktop, sources, deltas = self._populate_stage()
        package = self.stage / desktop["windows-x64-zip"]
        original = package.read_bytes()
        with zipfile.ZipFile(package, "a") as archive:
            extra = zipfile.ZipInfo("Iris Next/another.txt")
            extra.external_attr = 0o100644 << 16
            archive.writestr(extra, b"unlisted")
        with self.assertRaisesRegex(ValueError, "next-build"):
            self.build(sources, deltas)
        package.write_bytes(original)
        delta = self.stage / deltas[0]["name"]
        with zipfile.ZipFile(delta) as archive:
            actual = json.loads(archive.read("delta-manifest.json"))
        for change in ("missing", "wrong", "extra", "deleted", "mode", "control"):
            body = deepcopy(actual)
            with zipfile.ZipFile(delta, "w") as archive:
                row = body["entries"][0]
                if change in ("missing", "wrong"):
                    row.update(op="replace", blob_id="0")
                    if change == "wrong":
                        archive.writestr("blobs/0", b"wrong bytes")
                elif change == "extra":
                    archive.writestr("unlisted", b"ignored")
                elif change == "control":
                    row.update(op="patch", patch_id="0", base_sha256="e" * 64,
                               target_size=row.pop("size"), target_sha256=row.pop("sha256"))
                    for suffix in ("ctrl", "extra", "diff"):
                        archive.writestr("patches/0." + suffix, b"bad")
                elif change == "mode":
                    row["mode"] = 0o777
                else:
                    body["deleted"] = ["../outside"]
                archive.writestr("delta-manifest.json", json.dumps(body))
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.build(sources, deltas)
        with self.assertRaisesRegex(ValueError, "another program tree"):
            self.build(sources, [dict(deltas[0], target_tree_sha256="d" * 64)])

    def test_command_rechecks_the_separately_kept_digest_and_redacts_errors(self):
        _, sources, deltas = self._populate_stage()
        shared = ["--dir", str(self.stage), "--coverage-sha256", self.coverage, "--commit", COMMIT]
        for key, content in (("runs", self.runs), ("jobs", self.jobs)):
            path = self.root / (key + ".json")
            path.write_text(json.dumps(content), encoding="utf-8")
            shared.extend(["--" + key, str(path)])
        delta_index = self.root / "deltas.json"
        delta_index.write_text(json.dumps(deltas), encoding="utf-8")
        build = ["build", *shared, "--version", VERSION, "--build", str(BUILD), "--repository", REPO,
                 "--tag", TAG, "--deltas", str(delta_index), "--run-id", str(RUN_ID)]
        for key, name in sources.items():
            build.extend(["--" + key, name])
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(candidate.main(build), 0)
        result = json.loads(out.getvalue())
        self.assertTrue(result["built"])
        self.assertIs(result["release_authorized"], False)
        path = self.stage / candidate.MANIFEST_FILENAME
        pinned = result["manifest_sha256"]
        self.assertEqual(hashlib.sha256(path.read_bytes()).hexdigest(), pinned)
        verify = ["verify", *shared, "--manifest", str(path), "--manifest-sha256"]
        for tail in (["d" * 64], [pinned, "--publication", str(self.root / "unverified.json")],
                     [pinned, "--qualification", str(self.root / "missing-private-path.json")]):
            errors = io.StringIO()
            with self.subTest(tail=tail), contextlib.redirect_stderr(errors):
                self.assertEqual(candidate.main(verify + tail), 1)
                self.assertNotIn(str(self.root), errors.getvalue())
                self.assertNotIn("missing-private-path", errors.getvalue())

    def test_late_change_and_mismatched_job_identity_stop_handoff(self):
        desktop, sources, deltas = self._populate_stage()
        changed = self.stage / desktop["linux-x64-appimage"]
        original = changed.read_bytes()
        fingerprint = candidate._sha256_file

        def swap(path):
            result = fingerprint(path)
            if path == changed:
                changed.write_bytes(original[:-1] + b"Z")
            return result

        with patch.object(candidate, "_sha256_file", side_effect=swap), self.assertRaises(ValueError):
            self.build(sources, deltas)
        self.assertFalse((self.stage / candidate.MANIFEST_FILENAME).exists())
        changed.write_bytes(original)
        self.build(sources, deltas)
        self.jobs["jobs"][0]["id"] += 1000
        with self.assertRaisesRegex(ValueError, "checks"):
            candidate.verify_candidate(self.stage, self.stage / candidate.MANIFEST_FILENAME,
                                       runs_snapshot=self.runs, jobs_snapshot=self.jobs)

    def test_next_checks_gate_matches_preview_matrix_and_preserves_legacy_block(self):
        # Matrix parity between check-release-gate.py and preview-next-checks.py.
        self.assertEqual(GATE["NEXT_REQUIRED_STEPS"], PREVIEW_CHECKS["PUSH_STEPS"])
        self.assertEqual(GATE["NEXT_DESKTOP_RUNNERS"], PREVIEW_CHECKS["DESKTOP_RUNNERS"])

        passed, reason = GATE["next_jobs_verdict"](self.jobs, ATTEMPT, run_id=RUN_ID, sha=COMMIT)
        self.assertTrue(passed, reason)

        # Legacy jobs_verdict MUST STILL reject the Next push payload.
        legacy_passed, legacy_reason = GATE["jobs_verdict"](self.jobs, ATTEMPT, run_id=RUN_ID, sha=COMMIT)
        self.assertFalse(legacy_passed)
        self.assertIn("shared latest", legacy_reason)

        # CLI `next-checks` subcommand passes via mock fetch and reports release_authorized=false.
        def fake_fetch(path: str):
            if "workflow_runs" in path or "/runs?head_sha=" in path:
                return self.runs
            if f"/runs/{RUN_ID}/attempts/{ATTEMPT}/jobs" in path:
                return self.jobs
            raise AssertionError(f"unexpected path: {path}")

        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = GATE["main"](["next-checks", "--repo", "Alpenl/iris", "--sha", COMMIT], fetch=fake_fetch)
        self.assertEqual(code, 0)
        self.assertIn("release_authorized=false", out.getvalue())

        # Mixed attempt, missing Linux job, missing Wayland step, wrong runner, extra legacy job MUST fail.
        for label, mutate in (
            ("mixed_attempt", lambda j: j[0].update(run_attempt=ATTEMPT - 1)),
            ("wrong_sha", lambda j: j[0].update(head_sha="c" * 40)),
            ("missing_linux", lambda j: j.remove(next(x for x in j if x["name"] == "Next Linux (native build)"))),
            ("missing_wayland_step", lambda j: next(x for x in j if x["name"] == "Next Linux (native build)")["steps"].pop()),
            ("conflicting_runner", lambda j: next(x for x in j if x["name"] == "Next Windows").update(labels=["macos-15"])),
            ("legacy_job_mixed_in", lambda j: j.append(dict(j[0], id=999, name="windows"))),
        ):
            mutated = deepcopy(self.jobs)
            mutate(mutated["jobs"])
            mutated["total_count"] = len(mutated["jobs"])
            ok, msg = GATE["next_jobs_verdict"](mutated, ATTEMPT, run_id=RUN_ID, sha=COMMIT)
            with self.subTest(label=label):
                self.assertFalse(ok, msg)

    def test_seven_artifact_candidate_build_and_verify_roundtrip(self):
        _, sources, deltas = self._populate_stage()
        doc = candidate.build_candidate(
            self.stage,
            version=VERSION,
            build=BUILD,
            commit=COMMIT,
            repository=REPO,
            tag=TAG,
            runs_snapshot=self.runs,
            jobs_snapshot=self.jobs,
            run_id=RUN_ID,
            coverage_sha256=self.coverage,
            source_files=sources,
            deltas=deltas,
        )
        self.assertEqual(doc["schema"], 3)
        self.assertEqual(doc["channel"], "next-candidate")
        self.assertIs(doc["legacy_latest_untouched"], True)
        self.assertEqual(doc["legacy_upgrade_prompt"], "disabled")
        self.assertIs(doc["release_authorized"], False)
        self.assertNotIn("candidate_qualified", doc)
        self.assertEqual(doc["checks"]["job_ids"], {job["name"]: job["id"] for job in self.jobs["jobs"]})
        self.assertEqual(doc["zip_inputs"].keys(), {key for key in iris_tasks.RELEASE_FILES if key.endswith("-zip")})
        self.assertEqual(doc["zip_inputs"]["macos-arm64-zip"]["tree_sha256"], deltas[0]["target_tree_sha256"])
        self.assertIs(doc["publish_approval_separate"], True)
        self.assertEqual(set(doc["artifacts"].keys()), iris_tasks.RELEASE_FILES)

        manifest_path = self.stage / candidate.MANIFEST_FILENAME
        digest = hashlib.sha256(manifest_path.read_bytes()).hexdigest()
        verified = candidate.verify_candidate(
            self.stage,
            manifest_path,
            runs_snapshot=self.runs,
            jobs_snapshot=self.jobs,
            expected_commit=COMMIT,
            expected_coverage_sha256=self.coverage,
            expected_manifest_sha256=digest,
        )
        self.assertEqual(verified, doc)

        # CLI verify roundtrip succeeds and keeps release_authorized=false.
        runs_file = self.root / "runs.json"
        jobs_file = self.root / "jobs.json"
        runs_file.write_text(json.dumps(self.runs), encoding="utf-8")
        jobs_file.write_text(json.dumps(self.jobs), encoding="utf-8")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = candidate.main([
                "verify",
                "--dir", str(self.stage),
                "--manifest", str(manifest_path),
                "--runs", str(runs_file),
                "--jobs", str(jobs_file),
                "--commit", COMMIT,
                "--coverage-sha256", self.coverage,
                "--manifest-sha256", digest,
            ])
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out.getvalue()), dict(release_authorized=False, verified=True,
                         manifest_sha256=digest, manual_review_required=True, platform_signatures_verified=False,
                         history_audited=False))

    def test_rejects_missing_appimage_extra_files_tampering_and_policy_violations(self):
        # Missing Linux AppImage must fail build.
        _, sources, deltas = self._populate_stage(omit_role="linux-x64-appimage")
        with self.assertRaisesRegex(ValueError, "linux-x64-appimage"):
            candidate.build_candidate(
                self.stage,
                version=VERSION,
                build=BUILD,
                commit=COMMIT,
                repository=REPO,
                tag=TAG,
                runs_snapshot=self.runs,
                jobs_snapshot=self.jobs,
                run_id=RUN_ID,
                coverage_sha256=self.coverage,
                source_files=sources,
                deltas=deltas,
            )

        # Restore AppImage and test policy before writing any metadata.
        desktop, sources, deltas = self._populate_stage()
        # 1. Non-0.0.x version and legacy repository refused.
        for bad_kwargs in (
            {"version": "0.1.0"},
            {"version": "1.0.0"},
            {"repository": "Alpenl/iris"},
            {"tag": "latest"},
            {"tag": "next-v0.0.63"},
            {"tag": "next-dev"},
            {"build": True},
            {"build": 65536},
            {"coverage_sha256": "0" * 64},
        ):
            with self.subTest(bad_kwargs=bad_kwargs), self.assertRaises(ValueError):
                self.build(sources, deltas, **bad_kwargs)
        doc = self.build(sources, deltas)
        manifest_path = self.stage / candidate.MANIFEST_FILENAME
        original_manifest = manifest_path.read_bytes()

        # 2. latest.json / latest.json.sig collision refused.
        for forbidden in ("latest.json", "latest.json.sig", "LATEST.JSON"):
            collision = self.stage / forbidden
            collision.write_bytes(b"{}")
            with self.subTest(collision=forbidden), self.assertRaisesRegex(ValueError, "legacy"):
                candidate.verify_candidate(self.stage, manifest_path, runs_snapshot=self.runs, jobs_snapshot=self.jobs)
            collision.unlink()

        # 3. Extra unapproved file in staging directory refused.
        stray = self.stage / "unexpected-extra.bin"
        stray.write_bytes(b"stray")
        with self.assertRaisesRegex(ValueError, "unexpected unapproved files"):
            candidate.verify_candidate(self.stage, manifest_path, runs_snapshot=self.runs, jobs_snapshot=self.jobs)
        stray.unlink()

        # 4. Enabled legacy prompt, legacy_latest_untouched=False, or release_authorized=True refused.
        for field, bad_val in (
            ("legacy_upgrade_prompt", "enabled"),
            ("legacy_latest_untouched", False),
            ("release_authorized", True),
            ("publish_approval_separate", False),
            ("candidate_qualified", True),
            ("release_authorized", 0),
            ("schema", 2),
            ("channel", "stable"),
        ):
            tampered = dict(doc, **{field: bad_val})
            manifest_path.write_bytes(candidate._manifest_bytes(tampered))
            with self.subTest(field=field), self.assertRaises(ValueError):
                candidate.verify_candidate(self.stage, manifest_path, runs_snapshot=self.runs, jobs_snapshot=self.jobs)
        manifest_path.write_bytes(original_manifest)

        # 5. Tampered AppImage bytes refused.
        appimage = self.stage / desktop["linux-x64-appimage"]
        original = appimage.read_bytes()
        appimage.write_bytes(original[:-1] + b"Z")
        with self.assertRaisesRegex(ValueError, "fingerprint mismatch"):
            candidate.verify_candidate(self.stage, manifest_path, runs_snapshot=self.runs, jobs_snapshot=self.jobs)
        appimage.write_bytes(original)

        # 6. Mismatched coverage digest refused.
        with self.assertRaisesRegex(ValueError, "coverage_sha256 mismatch"):
            candidate.verify_candidate(
                self.stage,
                manifest_path,
                runs_snapshot=self.runs,
                jobs_snapshot=self.jobs,
                expected_coverage_sha256="0" * 64,
            )

    def test_candidate_vs_publish_approval_separation(self):
        _, sources, deltas = self._populate_stage()
        doc = candidate.build_candidate(
            self.stage,
            version=VERSION,
            build=BUILD,
            commit=COMMIT,
            repository=REPO,
            tag=TAG,
            runs_snapshot=self.runs,
            jobs_snapshot=self.jobs,
            run_id=RUN_ID,
            coverage_sha256=self.coverage,
            source_files=sources,
            deltas=deltas,
        )
        manifest_digest = hashlib.sha256((self.stage / candidate.MANIFEST_FILENAME).read_bytes()).hexdigest()
        cand_approval = {
            "stage": "candidate-qualification",
            "approval_id": "cand-review-001",
            "commit": COMMIT,
            "candidate_sha256": manifest_digest,
            "performed_by": "builder-bot",
            "reviewed_by": "auditor-1",
            "reviewed_on": "2026-12-30",
        }
        # Candidate qualification alone NEVER authorizes publication.
        only_cand = candidate.verify_approval_separation(doc, manifest_digest, cand_approval, None)
        self.assertEqual(only_cand, dict(qualification_record_matches=True, publication_record_matches=False,
                                         release_authorized=False))

        pub_approval = {
            "stage": "release-publication",
            "approval_id": "pub-review-002",
            "commit": COMMIT,
            "candidate_sha256": manifest_digest,
            "performed_by": "release-mgr",
            "reviewed_by": "auditor-2",
            "reviewed_on": "2026-12-30",
        }
        both = candidate.verify_approval_separation(doc, manifest_digest, cand_approval, pub_approval)
        self.assertTrue(both["qualification_record_matches"])
        self.assertTrue(both["publication_record_matches"])
        self.assertIs(both["release_authorized"], False)
        fake = "c" * 64
        with self.assertRaisesRegex(ValueError, "invalid manifest digest"):
            candidate.verify_approval_separation(doc, fake, dict(cand_approval, candidate_sha256=fake),
                                                  dict(pub_approval, candidate_sha256=fake))

        # Reusing approval ID, self-approval, wrong stage, or mismatched digest MUST fail.
        for label, c_ov, p_ov in (
            ("reused_id", {}, {"approval_id": cand_approval["approval_id"]}),
            ("same_id_case", {}, {"approval_id": cand_approval["approval_id"].upper()}),
            ("premature", {}, {"reviewed_on": "2026-12-29"}),
            ("self_review_cand", {"reviewed_by": "builder-bot"}, {}),
            ("self_review_pub", {}, {"reviewed_by": "release-mgr"}),
            ("wrong_stage", {}, {"stage": "candidate-qualification"}),
            ("wrong_digest", {}, {"candidate_sha256": "0" * 64}),
        ):
            with self.subTest(label=label), self.assertRaises(ValueError):
                candidate.verify_approval_separation(
                    doc,
                    manifest_digest,
                    dict(cand_approval, **c_ov),
                    dict(pub_approval, **p_ov),
                )

    def test_export_desktop_packages_and_redelivery_inventory_verification(self):
        _, sources, deltas = self._populate_stage()
        doc = candidate.build_candidate(
            self.stage,
            version=VERSION,
            build=BUILD,
            commit=COMMIT,
            repository=REPO,
            tag=TAG,
            runs_snapshot=self.runs,
            jobs_snapshot=self.jobs,
            run_id=RUN_ID,
            coverage_sha256=self.coverage,
            source_files=sources,
            deltas=deltas,
        )
        # Export the verified 7-artifact set into a clean package dir & independent inventory
        # and verify through site_delivery.package_files (works on shallow checkouts too).
        packages_dir = candidate.export_desktop_packages(self.stage, doc, self.root / "seven-packages-standalone")
        inv_obj = candidate.to_redelivery_inventory(doc)
        delivery = inv_obj["redelivery"]
        feed = dict(schema=1, tag=TAG, html_url=f"https://github.com/{REPO}/releases/tag/{TAG}",
                    version=VERSION, assets=list(doc["artifacts"].values()), deltas=doc["deltas"])
        redelivery.check_update_fields(json.dumps(feed).encode(), delivery, self.stage)
        feed["deltas"] = [dict(doc["deltas"][0], target_tree_sha256="f" * 64)]
        with self.assertRaisesRegex(ValueError, "independent inventory"):
            redelivery.check_update_fields(json.dumps(feed).encode(), delivery, self.stage)
        inv_path = self.root / "standalone-inventory.json"
        inv_bytes = (json.dumps(inv_obj, indent=2, sort_keys=True) + "\n").encode("utf-8")
        inv_path.write_bytes(inv_bytes)
        inv_sha = hashlib.sha256(inv_bytes).hexdigest()

        identity, checked, manifest = site_delivery.package_files(
            (str(packages_dir), str(inv_path), inv_sha),
            legacy_revision="a0453e7320117f7a67bff1612b89a83cf6a1cd97",
            check_manifest=False,
        )
        self.assertEqual(identity, (VERSION, BUILD, COMMIT, "stable"))
        self.assertEqual(set(checked.keys()), iris_tasks.RELEASE_FILES)
        self.assertIsNone(manifest)
        renamed = deepcopy(doc)
        renamed["artifacts"]["windows-x64-zip"]["name"] = "../outside"
        for origin in (renamed, doc):
            if origin is doc:
                (self.stage / doc["artifacts"]["windows-x64-zip"]["name"]).write_bytes(b"swapped")
            output = self.root / "unapproved-export"
            with self.assertRaises(ValueError):
                candidate.export_desktop_packages(self.stage, origin, output)
            self.assertFalse(output.exists())

    @staticmethod
    def _shallow_baseline_git(repo_root, *args, optional=False):
        """Serve the exact frozen baseline blobs when CI runs in a shallow checkout."""
        baseline_source = site_preview.docs.BASELINE["source"]
        if args == ("cat-file", "-e", baseline_source):
            return b""
        if len(args) == 3 and args[:2] == ("cat-file", "blob"):
            prefix = baseline_source + ":"
            if args[2].startswith(prefix):
                rel = args[2][len(prefix):]
                if rel in (
                    "LICENSE-MIT",
                    "examples/registry.json",
                    "examples/plugins/study/plugin.json",
                    "docs/PLUGIN_PANELS.md",
                    "docs/PLUGIN_CONTENT.md",
                    "docs/PLUGIN_PLAYBACK.md",
                ):
                    return (ROOT / rel).read_bytes()
                if rel == "LICENSE-APACHE":
                    return (ROOT / "third_party/gpui_renderer_d3d11/LICENSE-APACHE").read_bytes()
                if rel == "crates/iris-api/README.md":
                    lines = [""] * 11
                    lines[4] = (
                        "Rust crate 0.0.9 exposes wire API 0.0.9. See the "
                        "[panel and text area guide](https://github.com/Alpenl/iris/blob/main/docs/PLUGIN_PANELS.md) "
                        "and the [Markdown notebook example](https://github.com/Alpenl/iris/tree/main/examples/plugins/study) "
                        "alongside `examples/plugins/notes` and `examples/plugins/text-preview` in the same checkout. "
                        "Use the minimum wire API required by your plugin in its manifest."
                    )
                    lines[6] = (
                        "See the [content panel guide](https://github.com/Alpenl/iris/blob/main/docs/PLUGIN_CONTENT.md) "
                        "for rich text, collection reads, scoped editor submissions and optional file uploads."
                    )
                    lines[10] = (
                        "The playback contract separates source row identity, playable media identity and playlist position. "
                        "API 0.1.3 also adds optional media details, explicit start intent, timed text and host-rendered audio views. "
                        "See the [playback guide](https://github.com/Alpenl/iris/blob/main/docs/PLUGIN_PLAYBACK.md)."
                    )
                    return ("\n".join(lines) + "\n").encode("utf-8")
                if rel == "crates/iris-plugin-sdk/README.md":
                    lines = [""] * 15
                    lines[6] = (
                        "See the [content panel guide](https://github.com/Alpenl/iris/blob/main/docs/PLUGIN_CONTENT.md) "
                        "for the `content` subscription, rich text, incremental collections, scoped editor submissions and explicit results."
                    )
                    lines[10] = (
                        "Declare the minimum API in the manifest. Use `SourceEntryBuilder::playback_id` for repeated items, "
                        "`PageBuilder::revision` for finite groups and `StreamBuilder::playlist_index` to identify the current occurrence "
                        "in a returned playlist. The host resolves media on demand. The helpers `ui::playback::open_with_start` and "
                        "`ui::playback::set_timed_text` express start intent and attach a bounded transcript to the active media. "
                        "See the [source and layout examples](https://github.com/Alpenl/iris/blob/main/docs/PLUGIN_PLAYBACK.md) "
                        "for authorization and limits."
                    )
                    lines[14] = (
                        "Use [iris-plugin-template](https://github.com/iris-plugins/iris-plugin-template) or start a Rust library. "
                        "Rust crates `iris-plugin-sdk` and `iris-api` 0.0.9 target wire API 0.0.9 (adding timed audience activity to timeline metadata). "
                        "See the [panel and text area guide](https://github.com/Alpenl/iris/blob/main/docs/PLUGIN_PANELS.md) and the "
                        "[Markdown notebook example](https://github.com/Alpenl/iris/tree/main/examples/plugins/study) alongside "
                        "`examples/plugins/notes` and `examples/plugins/text-preview` in the same checkout. Cargo versions track Rust source compatibility. "
                        "The manifest declares the minimum wire API. Until both `iris-plugin-sdk` and `iris-api` are available at the required version on crates.io, "
                        "use a local checkout. Projects generated by `scripts/iris-plugin.py init` include both crates under `vendor/`. "
                        "Commit this directory with the generated workflow so the same sources are available on CI."
                    )
                    return ("\n".join(lines) + "\n").encode("utf-8")
        raise ValueError(f"unexpected frozen git lookup in shallow fixture: {args!r}")

    def _run_seven_artifact_site_preview_rehearsal(self, work_dir: Path):
        _, sources, deltas = self._populate_stage()
        doc = candidate.build_candidate(
            self.stage,
            version=VERSION,
            build=BUILD,
            commit=COMMIT,
            repository=REPO,
            tag=TAG,
            runs_snapshot=self.runs,
            jobs_snapshot=self.jobs,
            run_id=RUN_ID,
            coverage_sha256=self.coverage,
            source_files=sources,
            deltas=deltas,
        )
        # Export the verified 7-artifact set into a clean package dir & independent inventory.
        packages_dir = candidate.export_desktop_packages(self.stage, doc, work_dir / "seven-packages")
        inv_obj = candidate.to_redelivery_inventory(doc)
        inv_path = work_dir / "independent-inventory.json"
        inv_bytes = (json.dumps(inv_obj, indent=2, sort_keys=True) + "\n").encode("utf-8")
        inv_path.write_bytes(inv_bytes)
        inv_sha = hashlib.sha256(inv_bytes).hexdigest()

        now = 1_767_000_000
        # 1. Offline bilingual Next review over the exact 7 local packages.
        draft, review, data = site_preview.prepare_offline(
            now=now,
            packages=(str(packages_dir), str(inv_path), inv_sha),
        )
        self.assertEqual(set(data["packages"].keys()), iris_tasks.RELEASE_FILES)
        self.assertIs(data["downloads_enabled"], False)
        self.assertIs(data["publication_authorized"], False)
        self.assertIs(data["release_eligible"], False)
        site_dir = work_dir / "offline-site"
        staged_id = site_preview.stage(site_dir, draft, review, now=now)
        self.assertEqual(site_preview.readback(site_dir, review, now=now + 10), staged_id)

        # 2. Platform withdrawal pause (Linux only, then all platforms).
        all_platforms = ["linux-x86_64", "macos-arm64", "macos-x86_64", "windows-x86_64"]
        for scope in (["linux-x86_64"], ["all"]):
            w_draft, w_review, w_data = site_preview.prepare_offline(
                now=now + 20,
                packages=(str(packages_dir), str(inv_path), inv_sha),
                withdrawn=scope,
            )
            self.assertEqual(
                w_data["withdrawn"],
                ["linux-x86_64"] if scope == ["linux-x86_64"] else all_platforms,
            )
            self.assertIn("Withdrawal drill", w_draft["en/index.html"])
            self.assertIn("撤回演练", w_draft["zh-Hans/index.html"])
            self.assertIs(w_data["downloads_enabled"], False)
            w_dir = work_dir / f"withdrawn-{'_'.join(scope)}"
            site_preview.stage(w_dir, w_draft, w_review, now=now + 20)
            site_preview.readback(w_dir, w_review, now=now + 25)

        # 3. Historical erratum + switchback rehearsal without altering signed bytes.
        selected = site_preview.sources()
        report = site_preview.inspect_inputs(selected)
        base_draft, base_review = site_preview.prepare(report, now=now)
        # Rehearse isolated erratum with synthetic manifest matching report's expected manifest_sha256.
        synthetic_manifest = json.dumps({
            "version": report["player"],
            "tag": "v" + report["player"],
            "notes": "Original EN note\n原始中文说明\n",
        }).encode("utf-8")
        erratum_report = dict(
            report,
            installers_verified=True,
            manifest_sha256=hashlib.sha256(synthetic_manifest).hexdigest(),
        )
        err_draft, err_review = site_preview.prepare(
            erratum_report,
            now=now + 30,
            previous=base_review,
            erratum={
                "verified_manifest": synthetic_manifest,
                "reviewed_notes": {"en": "Original EN note", "zh-CN": "原始中文说明"},
                "decision": "M5-2b",
                "issued": "2026-12-30",
            },
        )
        self.assertIn("erratum.html", err_draft["en/index.html"])
        self.assertIn("erratum.html", err_draft["zh-CN/index.html"])
        err_dir = work_dir / "erratum-site"
        site_preview.stage(err_dir, err_draft, err_review, now=now + 30)
        site_preview.readback(err_dir, err_review, now=now + 35)
        # Legacy switchback withdrawal disables downloads irreversibly.
        sw_draft, sw_review = site_preview.prepare(
            erratum_report,
            now=now + 40,
            previous=err_review,
            withdrawn=True,
        )
        self.assertTrue(sw_review.withdrawn)
        self.assertIn("withdrawn", sw_draft["en/index.html"].lower())
        with self.assertRaisesRegex(ValueError, "withdrawn version"):
            site_preview.prepare(erratum_report, now=now + 50, previous=sw_review, withdrawn=False)

    def test_end_to_end_seven_artifact_site_preview_pause_erratum_and_switchback(self):
        has_full_history = (
            site_preview.legacy.git(
                site_preview.docs.ROOT,
                "cat-file",
                "-e",
                site_preview.docs.BASELINE["source"],
                optional=True,
            )
            is not None
        )
        # Always verify the shallow-checkout fixture path so CI shallow clones never skip
        # this 7-artifact preview/withdrawal/erratum/switchback gate (IR-127).
        shallow_work = self.root / "shallow-run"
        shallow_work.mkdir()
        with patch.object(site_preview.legacy, "git", side_effect=self._shallow_baseline_git):
            self._run_seven_artifact_site_preview_rehearsal(shallow_work)

        # When full git history is present, also run directly against the real frozen git objects.
        if has_full_history:
            self.stage = self.root / "candidate-full"
            self.stage.mkdir()
            full_work = self.root / "full-run"
            full_work.mkdir()
            self._run_seven_artifact_site_preview_rehearsal(full_work)


if __name__ == "__main__":
    unittest.main()
