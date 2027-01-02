"""Exercise real C, D1, D2 and recovery with local disposable Git history only."""
from contextlib import redirect_stdout
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

if __package__:
    from . import iris_evidence as evidence, iris_tasks as tasks
else:
    import iris_evidence as evidence
    import iris_tasks as tasks


class EvidenceTests(unittest.TestCase):
    def git(self, *args):
        return subprocess.check_output(
            ["git", "-c", "user.name=Test", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false",
             "-c", "core.autocrlf=false", *args], cwd=self.root, text=True).strip()

    def commit(self):
        self.git("add", ".")
        # [ ] -> [x] preserves size. A copied fixture may also preserve the
        # indexed timestamp on Windows. Force Git to read the register bytes.
        self.git("add", "--renormalize", "--", "docs/TASKS.md", "docs/ACCEPTANCE.md")
        self.git("commit", "-qm", "fixture")
        self.head = self.git("rev-parse", "HEAD")

    def setUp(self):
        self.work = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.root = self.work / "repo"
        (self.root / "docs").mkdir(parents=True)
        self.git("init", "-q")
        for name in ("TASKS.md", "ACCEPTANCE.md", "FEATURES.md", "ARCHITECTURE-ACCEPTANCE.md"):
            body = (Path(__file__).resolve().parents[1] / "docs" / name).read_text(encoding="utf-8")
            body = body.replace("- [x] <a ", "- [ ] <a ")
            body = re.sub(r'(?m)^(\| <a id="m.*\|) [^|]* \|$', r"\1 待验 |", body)
            (self.root / "docs" / name).write_bytes(body.encode())
        self.commit()
        self.candidate = self.head
        self.manifest = self.work / "artifacts"
        self.manifest.write_bytes(b"fixture list")
        self.shared = dict(run_id="local", performed_by="agent", reviewed_by="owner",
                           review_id="review", reviewed_on="2026-12-29")

    def summary(self, key):
        return dict(schema=1, task=key, dirty=False, revision=self.candidate, base=self.candidate,
                    checks=[dict(id=k, status="passed", matched=1, sha256="b"*64) for k in ("local", "ci")])

    def prepare(self, *keys, out=None, patch=None, **extra):
        entries = []
        for key in keys:
            file = self.work / (key + ".json")
            file.write_text(json.dumps(self.summary(key) | (patch or {})), encoding="utf-8")
            entries.append({"summary": file.name, **extra})
        batch = self.work / "batch.json"
        batch.write_text(json.dumps(dict(self.shared, results=entries, artifact=self.manifest.name)), encoding="utf-8")
        out = out or self.work / self.head
        result = evidence.prepare(self.root, self.head, batch, out)
        self.assertTrue(result["manual_review_required"])
        self.assertEqual(self.git("status", "--porcelain"), "")
        return out

    def register(self, *keys):
        shutil.copytree(self.prepare(*keys), self.root, dirs_exist_ok=True)
        self.commit()
        return tasks.load_records(self.root, full=True)

    def public(self, key, **changes):
        record = self.summary(key) | self.shared | dict(scope="通用", artifact_sha256="a"*64)
        record.update(changes)
        path = self.work / "public.json"
        path.write_text(json.dumps(record), encoding="utf-8")
        args = SimpleNamespace(id=key, base=record["base"], verify_receipt=path, verify=None)
        out = io.StringIO()
        with redirect_stdout(out):
            tasks.print_task(self.root, args, (self.head, False))
        return json.loads(out.getvalue())

    def test_public_preflight_is_stricter_than_an_experiment(self):
        self.assertEqual(self.public("M0-4a")["evidence"], "receipt_valid")
        for patch in ({"raw_log": "unexpected"}, {"reviewed_by": "Agent"}, {"artifact_sha256": ""},
                      {"scope": "桌面"}, {"reviewed_on": "2026-02-30"}, {"base": "0"*40}):
            with self.subTest(patch=patch), self.assertRaisesRegex(ValueError, "IRIS-TEST-001"):
                self.public("M0-4a", **patch)
        (self.root / "later").touch()
        self.commit()
        # A real commit that postdates C cannot serve as its baseline.
        later = self.head
        self.git("switch", "--detach", "-q", self.candidate)
        self.head = self.candidate
        with self.assertRaisesRegex(ValueError, "merge-base"):
            self.public("M0-4a", base=later)

    def test_original_registration_survives_integration_and_withdrawal_cannot_be_undone_by_copy(self):
        base = self.head
        self.git("switch", "-qc", "rewrite")
        (self.root / "implementation").touch()
        self.commit()
        self.candidate = self.head
        rows, _ = self.register("M0-4a")
        original = self.head
        self.git("switch", "-qc", "integration", base)
        (self.root / "unrelated").touch()
        self.commit()
        self.git("merge", "--no-ff", "-qm", "integrate", "rewrite")
        tasks.load_records(self.root, full=True)
        self.git("restore", "--source", base, "docs/TASKS.md")
        path = self.root / "docs/ACCEPTANCE.md"
        rel = rows["M0-4a"]["evidence_links"][0]
        page = path.read_text(encoding="utf-8").replace(f"通过 [回执]({rel})", f"待验 [回执]({rel})")
        path.write_bytes(page.encode())
        self.commit()
        tasks.load_records(self.root, full=True)
        self.git("restore", "--source", original, "docs")
        self.commit()
        with self.assertRaisesRegex(ValueError, "Reused withdrawn"):
            tasks.load_records(self.root, full=True)

    def test_proof_required_before_public_preflight_but_experiment_allowed(self):
        key = "M0-4e"
        context = tasks.task_context(self.root, key, (self.head, False))
        tasks.verify_evidence(context, self.summary(key), self.head)
        with self.assertRaisesRegex(ValueError, "Unmet prerequisites"):
            self.public(key)
        with self.assertRaisesRegex(ValueError, "Unmet prerequisites"):
            self.prepare(key)
        self.assertFalse((self.work / self.head).exists())

    def test_batch_and_successive_preflight_then_unrelated_commit(self):
        _, signed = self.register("M0-4e", "M0-4a")
        self.assertEqual(set(signed), {"M0-4e", "M0-4a"})
        self.assertEqual(signed["M0-4e"]["artifact_sha256"], sha256(self.manifest.read_bytes()).hexdigest())
        self.assertEqual(self.public("M0-4b")["evidence"], "receipt_valid")
        _, signed = self.register("M0-4b")
        self.assertEqual(tasks.registration_keys(self.root, self.candidate, self.head), set(signed))
        with self.assertRaisesRegex(ValueError, "already approved"):
            self.public("M0-4b")
        (self.root / "other").touch()
        self.commit()
        with self.assertRaisesRegex(ValueError, "beyond"):
            self.public("M0-4i")
        tasks.load_records(self.root, full=True)

    def test_cli_creates_external_draft_and_only_audits_clean_commits(self):
        for name in ("dev.py", "dev_disk.py", "rust_tests.py", "run_evidence.py", "iris_evidence.py",
                     "iris_tasks.py", "docs_baseline.py", "fixtures/iris-next-acceptance.json",
                     "fixtures/iris-next-baseline.json"):
            target = self.root / "scripts" / name
            target.parent.mkdir(exist_ok=True, parents=True)
            shutil.copyfile(Path(__file__).resolve().parent / name, target)
        self.commit()
        self.candidate = self.head
        self.prepare("M0-4a")
        out = self.work / "draft"
        command = [sys.executable, "-B", "scripts/dev.py", "evidence"]
        result = subprocess.check_output([*command, "prepare", self.work / "batch.json", "--out", out],
                                         cwd=self.root, text=True)
        self.assertEqual(json.loads(result)["prepared"], ["M0-4a"])
        self.assertEqual(self.git("status", "--porcelain"), "")
        shutil.copytree(out, self.root, dirs_exist_ok=True)
        self.assertNotEqual(subprocess.run([*command, "audit"], cwd=self.root, capture_output=True).returncode, 0)
        self.commit()
        report = json.loads(subprocess.check_output([*command, "audit"], cwd=self.root, text=True))
        self.assertEqual(report["approved"], 1)
        self.assertTrue(report["history_audited"])

    def test_drafts_never_overwrite_or_supply_success(self):
        for options in (dict(out=self.root / "new"), dict(out=self.work),
                        dict(patch={"checks": []}), dict(patch={"base": "0"*40}),
                        dict(patch={"dirty": True}), dict(revision=self.head)):
            with self.subTest(options=options), self.assertRaises(ValueError):
                self.prepare("M0-4a", **options)
        with self.assertRaisesRegex(ValueError, "duplicate"):
            self.prepare("M0-4a", "M0-4a")
        self.assertFalse((self.work / self.head).exists())
        self.assertEqual(self.git("status", "--porcelain"), "")

    def test_handoff_cannot_audit_or_prepare_for_a_previous_checkout(self):
        original = self.head
        self.prepare("M0-4a")
        output = self.work / "stale"
        (self.root / "concurrent-change").touch()
        for state in ("dirty", "later clean commit"):
            if state == "later clean commit":
                self.commit()
            for operation in ("audit", "prepare"):
                args = SimpleNamespace(operation=operation, batch=self.work / "batch.json", out=output)
                report = io.StringIO()
                with (self.subTest(state=state, operation=operation), redirect_stdout(report),
                      self.assertRaisesRegex(ValueError, "checkout")):
                    evidence.execute(self.root, args, (original, False))
                self.assertEqual(report.getvalue(), "")
                self.assertFalse(output.exists())
        self.assertEqual(self.git("status", "--porcelain"), "")

    def test_release_summary_cannot_substitute_for_private_delivery_materials(self):
        for key in tasks.CANDIDATE:
            output = self.work / key
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, "Missing private delivery controls"):
                self.prepare(key, out=output, enabled=[], support_sha256="a" * 64)
            self.assertFalse(output.exists())
        self.assertEqual(self.git("status", "--porcelain"), "")

    def test_audit_rechecks_after_history_and_ignores_an_inherited_checkout(self):
        revision = self.head
        with patch.dict(os.environ, {"GIT_DIR": str(self.root / ".git"), "GIT_WORK_TREE": str(self.root)}):
            with self.assertRaises(ValueError):
                tasks.check_base(self.work, revision, revision)
        with patch.dict(os.environ, {"GIT_DIR": str(self.work / "missing")}):
            self.assertEqual(self.public("M0-4a")["evidence"], "receipt_valid")
        audit = tasks.audit_history

        def concurrent_edit(*args):
            audit(*args)
            (self.root / "new-work").write_bytes(b"keep")

        with (patch.object(tasks, "audit_history", side_effect=concurrent_edit),
              self.assertRaisesRegex(ValueError, "checkout")):
            tasks.load_records(self.root, full=True)
        self.assertEqual((self.root / "new-work").read_bytes(), b"keep")

    def test_edit_while_rendering_registers_cannot_publish_a_stale_draft(self):
        self.prepare("M0-4a")
        pages = tasks.registration_pages
        output = self.work / "later"
        new_work = self.root / "concurrent-edit"

        def render(*args):
            result = pages(*args)
            new_work.write_bytes(b"keep this edit")
            return result

        with (patch.object(tasks, "registration_pages", side_effect=render),
              self.assertRaisesRegex(ValueError, "checkout")):
            evidence.prepare(self.root, self.head, self.work / "batch.json", output)
        self.assertFalse(output.exists())
        self.assertEqual(new_work.read_bytes(), b"keep this edit")

    def phase_history(self, *groups):
        # Hold the final receipts constant. Only the history of the two
        # registrations differs. The full 77/88 input sets are tested in
        # test_iris_governance, here we isolate the original C..D commits.
        rows, files = {}, {}
        required = ["local", "ci", *tasks.DESKTOP, "release"]
        for key in ("M5-1e", "M5-2a"):
            record = self.summary(key) | self.shared | dict(
                scope="发行", artifact_sha256="d" * 64, enabled=[], support_sha256="5" * 64,
                run_id="run-" + key, review_id="review-" + key,
                coverage_sha256=tasks.coverage_digest(rows, [], key),
                packages=dict.fromkeys(tasks.RELEASE_FILES, "f" * 64),
                checks=[dict(id=c, status="passed", matched=1, sha256="a" * 64) for c in required])
            raw = json.dumps(record).encode()
            rel = f"records/{key}/{sha256(raw).hexdigest()}.json"
            rows[key] = dict(scope="发行", required_checks=required, status="通过", evidence_links=[rel])
            files[key] = rel, raw
        folder = self.root / "docs"
        pages = [folder / name for name in ("TASKS.md", "ACCEPTANCE.md")]
        for group in groups:
            for key in group:
                rel, raw = files[key]
                target = folder / rel
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(raw)
                changed = tasks.registration_pages(*(p.read_text(encoding="utf-8") for p in pages), key, rel)
                for path, body in zip(pages, changed):
                    path.write_bytes(body.encode())
            self.commit()
        tasks.check_approvals(self.root, rows)
        tasks.check_history(self.root, rows, full=True)

    def test_prior_candidate_was_available_at_registration(self):
        self.phase_history(["M5-1e"], ["M5-2a"])

    def test_later_registration_cannot_backfill_a_missing_predecessor(self):
        with self.assertRaisesRegex(ValueError, "prior candidate"):
            self.phase_history(["M5-2a"], ["M5-1e"])

    def test_candidate_phases_cannot_share_a_registration(self):
        with self.assertRaisesRegex(ValueError, "separately"):
            self.phase_history(["M5-1e", "M5-2a"])

    def test_same_size_and_timestamp_registration_reads_actual_bytes(self):
        self.git("config", "core.checkstat", "minimal")
        self.git("config", "core.trustctime", "false")
        page = self.root / "docs/TASKS.md"
        stamp = (1_600_000_000,) * 2
        os.utime(page, stamp)
        self.git("update-index", "--refresh")
        before = page.read_bytes()
        shutil.copytree(self.prepare("M0-4a"), self.root, dirs_exist_ok=True)
        os.utime(page, stamp)
        self.assertNotEqual(before, page.read_bytes())
        self.assertEqual(len(before), page.stat().st_size)
        self.commit()
        tasks.load_records(self.root, full=True)
        # The actual audit must still reject a missing checkbox change.
        page.write_bytes(before)
        self.commit()
        with self.assertRaisesRegex(ValueError, "Registration differs"):
            tasks.registration_keys(self.root, self.candidate, self.head)

    def test_shallow_query_cannot_claim_full_audit(self):
        self.register("M0-4a")
        shallow = self.work / "shallow"
        self.git("clone", "-q", "--no-local", "--depth", "1", ".", str(shallow))
        result = tasks.task_context(shallow, "ready", (self.head, False))
        self.assertEqual(result["history"], "shallow")
        self.assertFalse(result["history_audited"])
        with self.assertRaisesRegex(ValueError, "Complete Git history"):
            tasks.load_records(shallow, full=True)

    def test_reverted_unregistered_json_is_not_a_permanent_approval(self):
        stray = self.root / "docs" / "records" / "typo.json"
        stray.parent.mkdir()
        stray.write_bytes(b"{}")
        self.commit()
        with self.assertRaisesRegex(ValueError, "unreferenced"):
            tasks.load_records(self.root)
        stray.unlink()
        self.commit()
        tasks.load_records(self.root, full=True)

    def test_missing_effective_receipt_needs_review_and_cannot_remain_approved(self):
        key = "M0-4a"
        rows, _ = self.register(key)
        rel = rows[key]["evidence_links"][0]
        self.git("restore", "--source", self.candidate, "docs")
        self.commit()
        with self.assertRaisesRegex(ValueError, "lost historical"):
            tasks.load_records(self.root, full=True)
        incident = dict(schema=1, task=key, lost_sha256=Path(rel).stem, reported_by="reporter",
                        incident_id="loss", review_id="review", reviewed_by="owner", reviewed_on="2026-12-29")
        with self.assertRaisesRegex(ValueError, "invalid incident"):
            raw = json.dumps(incident | {"reported_by": "Owner"}).encode()
            tasks.decode_receipt(key, sha256(raw).hexdigest()+".json", raw)
        raw = json.dumps(incident).encode()
        name = f"records/{key}/{sha256(raw).hexdigest()}.json"
        file = self.root / "docs" / name
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_bytes(raw)
        table = self.root / "docs" / "ACCEPTANCE.md"
        page = table.read_text(encoding="utf-8")
        line, = (row for row in page.splitlines() if row.startswith('| <a id="m0-4a">'))
        table.write_bytes(page.replace(line, line.replace("待验 |", f"待验 [事故]({name}) |")).encode())
        self.commit()
        _, approved = tasks.load_records(self.root, full=True)
        self.assertNotIn(key, approved)
        with self.assertRaises(ValueError):
            tasks.check_receipt(key, rows[key], incident)
        self.git("restore", "--source", self.candidate, "docs")
        self.commit()
        with self.assertRaisesRegex(ValueError, "lost historical"):
            tasks.load_records(self.root, full=True)


if __name__ == "__main__":
    unittest.main()
