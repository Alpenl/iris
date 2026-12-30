"""Tests for Next-dedicated 7-artifact candidate qualification, manifest verification, and site preview handoff."""

from __future__ import annotations

import contextlib
from copy import deepcopy
import hashlib
import io
import json
from pathlib import Path
import runpy
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [
    str(ROOT / "scripts/release"),
    str(ROOT / "scripts"),
    str(ROOT / "tests/probes/site"),
]

import iris_tasks
import next_candidate as candidate
import redelivery
import preview as site_preview
import site_delivery

GATE = runpy.run_path(str(ROOT / "scripts/release/check-release-gate.py"))
PREVIEW_CHECKS = runpy.run_path(str(ROOT / "scripts/preview-next-checks.py"))

COMMIT = "b" * 40
RUN_ID = 7777
ATTEMPT = 2
VERSION = "0.0.67"
BUILD = 3
REPO = "alpenl-next/iris-next"
TAG = "next-v0.0.67-rc1"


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
        for idx, (role, name) in enumerate(sorted(desktop.items()), 1):
            if role == omit_role:
                continue
            body = f"iris-next-artifact:{role}:{idx}:".encode() + (b"X" * (256 + idx * 17))
            (self.stage / name).write_bytes(body)
        sources = {
            "iris-source": f"IrisNext-{VERSION}-b{BUILD}.iris-corresponding-source.tar.gz",
            "rust-source": f"IrisNext-{VERSION}-b{BUILD}.rust-corresponding-source.tar.gz",
            "media-source": f"IrisNext-{VERSION}-b{BUILD}.corresponding-source.tar.gz",
        }
        for role, name in sources.items():
            (self.stage / name).write_bytes(f"source:{role}".encode())
        deltas = []
        if include_delta:
            delta_name = f"IrisNext-0.0.66-to-{VERSION}-macos-arm64.delta.zip"
            (self.stage / delta_name).write_bytes(b"compact-delta")
            deltas.append({
                "name": delta_name,
                "platform": "macos-arm64",
                "from_version": "0.0.66",
                "target_kind": "mac_app_zip",
                "target_tree_sha256": "c" * 64,
            })
        return desktop, sources, deltas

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
        self.assertEqual(doc["schema"], 2)
        self.assertEqual(doc["channel"], "next-candidate")
        self.assertIs(doc["legacy_latest_untouched"], True)
        self.assertEqual(doc["legacy_upgrade_prompt"], "disabled")
        self.assertIs(doc["release_authorized"], False)
        self.assertIs(doc["candidate_qualified"], True)
        self.assertIs(doc["publish_approval_separate"], True)
        self.assertEqual(set(doc["artifacts"].keys()), iris_tasks.RELEASE_FILES)

        manifest_path = self.stage / candidate.MANIFEST_FILENAME
        verified = candidate.verify_candidate(
            self.stage,
            manifest_path,
            runs_snapshot=self.runs,
            jobs_snapshot=self.jobs,
            expected_commit=COMMIT,
            expected_coverage_sha256=self.coverage,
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
            ])
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out.getvalue()), {"release_authorized": False, "verified": True})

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

        # Restore AppImage and verify full set, then inject every violation class.
        desktop, sources, deltas = self._populate_stage()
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
        manifest_path = self.stage / candidate.MANIFEST_FILENAME

        # 1. Non-0.0.x version and legacy repository refused.
        for bad_kwargs in (
            {"version": "0.1.0"},
            {"version": "1.0.0"},
            {"repository": "Alpenl/iris"},
            {"tag": "latest"},
        ):
            with self.subTest(bad_kwargs=bad_kwargs), self.assertRaises(ValueError):
                candidate.build_candidate(
                    self.stage,
                    version=bad_kwargs.get("version", VERSION),
                    build=BUILD,
                    commit=COMMIT,
                    repository=bad_kwargs.get("repository", REPO),
                    tag=bad_kwargs.get("tag", TAG),
                    runs_snapshot=self.runs,
                    jobs_snapshot=self.jobs,
                    run_id=RUN_ID,
                    coverage_sha256=self.coverage,
                    source_files=sources,
                    deltas=deltas,
                )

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
            ("channel", "stable"),
        ):
            tampered = dict(doc, **{field: bad_val})
            tampered_path = self.root / f"tampered-{field}.json"
            tampered_path.write_text(json.dumps(tampered), encoding="utf-8")
            with self.subTest(field=field), self.assertRaises(ValueError):
                candidate.verify_candidate(self.stage, tampered_path, runs_snapshot=self.runs, jobs_snapshot=self.jobs)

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
        self.assertEqual(only_cand, {"candidate_approved": True, "publish_approved": False, "release_authorized": False})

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
        self.assertTrue(both["candidate_approved"])
        self.assertTrue(both["publish_approved"])
        self.assertIs(both["release_authorized"], False)

        # Reusing approval ID, self-approval, wrong stage, or mismatched digest MUST fail.
        for label, c_ov, p_ov in (
            ("reused_id", {}, {"approval_id": cand_approval["approval_id"]}),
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

    def test_end_to_end_seven_artifact_site_preview_pause_erratum_and_switchback(self):
        if site_preview.legacy.git(
            site_preview.docs.ROOT,
            "cat-file",
            "-e",
            site_preview.docs.BASELINE["source"],
            optional=True,
        ) is None:
            self.skipTest("missing frozen baseline commit in shallow checkout; full site preview requires full git history")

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
        packages_dir = candidate.export_desktop_packages(self.stage, doc, self.root / "seven-packages")
        inv_obj = candidate.to_redelivery_inventory(doc)
        inv_path = self.root / "independent-inventory.json"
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
        site_dir = self.root / "offline-site"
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
            w_dir = self.root / f"withdrawn-{'_'.join(scope)}"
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
        err_dir = self.root / "erratum-site"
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


if __name__ == "__main__":
    unittest.main()
