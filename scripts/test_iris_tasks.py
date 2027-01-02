"""End-to-end queries use the same registers as the documentation check."""
from contextlib import redirect_stdout
import copy
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

if __package__:
    from . import iris_tasks as tasks
    from .iris_tasks import print_task, task_context, verify_evidence
else:
    import iris_tasks as tasks
    from iris_tasks import print_task, task_context, verify_evidence

ROOT = Path(__file__).resolve().parents[1]


class TaskTests(unittest.TestCase):
    def test_fresh_session(self):
        def query(key, encoding="utf-8"):
            return subprocess.run([sys.executable, "-B", str(ROOT / "scripts/dev.py"), "task", key],
                                  cwd=ROOT / "docs", capture_output=True, text=True, encoding="utf-8",
                                  env=dict(os.environ, PYTHONIOENCODING=encoding))

        def query_json(key, encoding="utf-8"):
            result = query(key, encoding)
            self.assertEqual(result.returncode, 0, f"dev.py task {key!r} failed: {result.stderr}")
            return json.loads(result.stdout)

        row, = query_json("M3-2c")["tasks"]
        self.assertEqual(row["features"], ["F22", "F28"])
        self.assertIn("V02", row["scenarios"])
        self.assertIn("WebDAV", row["scenarios"]["V02"]["action"])
        self.assertIn("M0-6g", row["requires"])
        self.assertNotIn("M3-2f", row["requires"])
        self.assertIn("PPTX", row["expected"])
        self.assertIn("linux-x11", row["required_checks"])
        self.assertEqual(query_json("M3-2c", "cp1252")["tasks"], [row])
        self.assertEqual({r["id"] for r in query_json("F40")["tasks"]},
                         {"M3-1b", "M3-1g", "M3-2j"})
        f23_rows = query_json("F23")["tasks"]
        self.assertEqual({r["id"] for r in f23_rows}, {"M2-1g", "M2-1h", "M2-1i"})
        m2_1i = next(r for r in f23_rows if r["id"] == "M2-1i")
        self.assertTrue(m2_1i["independent"])
        m5_2a, = query_json("M5-2a")["tasks"]
        self.assertNotIn("M2-1i", m5_2a["requires"])
        self.assertNotEqual(query("M0-99z").returncode, 0)
        ready = query_json("ready")
        self.assertIs(ready["manual_review_required"], True)
        self.assertNotIn("error", ready)
        self.assertNotEqual(ready["evidence"], "invalid")
        self.assertIsInstance(ready["tasks"], list)
        self.assertTrue(ready["tasks"], "expected non-empty ready task list")
        for item in ready["tasks"]:
            self.assertTrue(item["id"] and item["summary"])
            self.assertIsInstance(item["independent"], bool)
        self.assertIn("M3-2d", row["scenarios"]["V02"]["other_steps"])

    def test_ready_degradation_sets_invalid_evidence_and_error(self):
        with patch.object(tasks, "check_approvals", side_effect=ValueError("broken approvals")):
            degraded = task_context(ROOT, "ready", ("a" * 40, False))
        self.assertEqual(degraded["evidence"], "invalid")
        self.assertEqual(degraded["error"], "broken approvals")
        self.assertEqual(degraded["tasks"], [])
        self.assertIs(degraded["manual_review_required"], True)

    def test_receipt_can_only_enter_manual_review(self):
        with tempfile.TemporaryDirectory() as tmp:
            args = SimpleNamespace(id="M0-4e", base="b" * 40, verify=Path(tmp) / "receipt.json")
            data = {"schema": 1, "task": args.id, "revision": "a" * 40, "base": args.base, "dirty": False,
                    "checks": [{"id": name, "status": "passed", "matched": 1, "sha256": "c" * 64}
                               for name in ("local", "ci")]}
            payload = json.dumps(data)
            args.verify.write_text(payload, encoding="utf-8")
            output = io.StringIO()
            with redirect_stdout(output), patch.object(tasks, "source_state", return_value=("a" * 40, False)):
                self.assertEqual(print_task(ROOT, args, ("a" * 40, False)), 0)
            result = json.loads(output.getvalue())
            self.assertEqual(result["evidence"], "summary_valid")
            self.assertIs(result["manual_review_required"], True)
            self.assertEqual(result["tasks"], task_context(ROOT, args.id, ("a" * 40, False))["tasks"])
            for invalid in ('{"status":"not_run"}', '{"dirty":true,' + payload[1:],
                            '{"value":NaN,' + payload[1:], "not-json"):
                args.verify.write_text(invalid, encoding="utf-8")
                with self.subTest(invalid=invalid), self.assertRaisesRegex(ValueError, "IRIS-TEST-001"):
                    with redirect_stdout(io.StringIO()):
                        print_task(ROOT, args, ("a" * 40, False))

    def test_evidence_must_match_task_revision_scope_and_outcomes(self):
        context = task_context(ROOT, "M3-2c", ("a" * 40, False))
        row, = context["tasks"]
        data = {"schema": 1, "task": "M3-2c", "revision": "a" * 40, "dirty": False, "base": "b" * 40,
                "checks": [{"id": key, "status": "passed", "matched": 1, "sha256": "c" * 64}
                           for key in row["required_checks"]]}
        verify_evidence(context, data, "b" * 40)
        for patch in ({"task": "M3-2a"}, {"base": "d" * 40}, {"revision": "d" * 40},
                      {"dirty": True}, {"checks": []}, {"checks": data["checks"][:-1]},
                      {"checks": data["checks"] * 2}):
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                verify_evidence(context, data | patch, "b" * 40)
        for patch in ({"matched": 0}, {"matched": True}, {"status": "not_run"}, {"status": "failed"},
                      {"status": "skipped"}, {"sha256": ""}):
            bad = copy.deepcopy(data)
            bad["checks"][0].update(patch)
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                verify_evidence(context, bad, "b" * 40)
        with self.assertRaises(ValueError):
            verify_evidence(context | {"dirty": True}, data, "b" * 40)
        with self.assertRaises(ValueError):
            verify_evidence(task_context(ROOT, "F40", ("a" * 40, False)), data, "b" * 40)

    def test_checkout_must_still_match_when_the_summary_has_been_read(self):
        head = "a" * 40
        with tempfile.TemporaryDirectory() as tmp:
            args = SimpleNamespace(id="M0-4g", base="b" * 40, verify=Path(tmp) / "receipt.json")
            data = dict(schema=1, task=args.id, revision=head, base=args.base, dirty=False,
                        checks=[dict(id=name, status="passed", matched=1, sha256="c" * 64)
                                for name in ("local", "ci")])
            args.verify.write_text(json.dumps(data), encoding="utf-8")
            for final in (("f" * 40, False), (head, True), (None, None)):
                output = io.StringIO()
                with (self.subTest(final=final), redirect_stdout(output),
                      patch.object(tasks, "source_state", return_value=final),
                      self.assertRaisesRegex(ValueError, "IRIS-TEST-001.*checkout")):
                    print_task(ROOT, args, (head, False))
                self.assertEqual(output.getvalue(), "")

    def test_history_uses_the_same_checkout_as_source_state(self):
        overrides = {name: "other-checkout" for name in
                     ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR")}
        with (patch.dict(os.environ, overrides),
              patch.object(subprocess, "run", return_value=SimpleNamespace(returncode=0, stdout=b"commit\n")) as run):
            tasks.git(ROOT, "cat-file", "-t", "a" * 40)
        env = run.call_args.kwargs["env"]
        self.assertFalse(overrides.keys() & env.keys())
        self.assertEqual(env["GIT_NO_LAZY_FETCH"], "1")
        self.assertEqual(run.call_args.kwargs["cwd"], ROOT)

    def test_rejected_proposal_leaves_no_pass_or_link_for_the_next_run(self):
        head, key = "a" * 40, "M5-1e"
        checks = ["local", "ci", *tasks.DESKTOP, "release"]
        rows = {key: dict(scope="发行", status="待验", requires=[], evidence_links=[], required_checks=checks)}
        original = copy.deepcopy(rows)
        receipt = dict(schema=1, task=key, revision=head, base=head, dirty=False, scope="发行",
                       run_id="run", review_id="review", performed_by="runner", reviewed_by="owner",
                       reviewed_on="2026-12-29", artifact_sha256="c" * 64, support_sha256="d" * 64,
                       packages=dict.fromkeys(tasks.RELEASE_FILES, "e" * 64), enabled=[],
                       checks=[dict(id=name, status="passed", matched=1, sha256="f" * 64) for name in checks])

        def attempt(digest):
            raw = json.dumps(receipt | {"coverage_sha256": digest}).encode()
            tasks.validate_proposal(ROOT, head, rows, {}, {key: raw})

        with (patch.object(tasks, "check_base"),
              patch.object(tasks, "source_state", return_value=(head, False)) as state):
            with self.assertRaisesRegex(ValueError, "stale candidate coverage"):
                attempt("0" * 64)
            self.assertEqual(rows, original)
            valid = tasks.coverage_digest(rows, [], key)
            state.return_value = ("f" * 40, False)
            with self.assertRaisesRegex(ValueError, "checkout"):
                attempt(valid)
            self.assertEqual(rows, original)
            state.return_value = (head, False)
            attempt(valid)
            self.assertEqual(rows[key]["status"], "通过")
            self.assertEqual(len(rows[key]["evidence_links"]), 1)

    def test_recheck_impact_and_planning_wording_queries(self):
        for key, expected_affected in (("M2-1j", {"M2-2e", "M3-1f", "M4-2b", "M4-2f"}),
                                       ("M3-2c", {"M3-2d"}),
                                       ("M0-6h", {"M3-2e"})):
            row, = task_context(ROOT, key, ("a" * 40, False))["tasks"]
            with self.subTest(key=key):
                self.assertTrue(expected_affected <= set(row["affected_tasks"]))
                self.assertEqual(row["status"], "待验")
        v03_gate, = task_context(ROOT, "M3-1c", ("a" * 40, False))["tasks"]
        v03_replay, = task_context(ROOT, "M3-2h", ("a" * 40, False))["tasks"]
        self.assertIn("V03", v03_gate["scenarios"])
        self.assertIn("V03", v03_replay["scenarios"])
        self.assertIn("min_iris_version", v03_replay["expected"])
        v10_host, = task_context(ROOT, "M3-2e", ("a" * 40, False))["tasks"]
        self.assertIn("StaleHandle", v10_host["expected"])
        self.assertIn("音轨", v10_host["action"])
        prerelease, = task_context(ROOT, "M3-3f", ("a" * 40, False))["tasks"]
        self.assertIn("0.0.x", prerelease["action"])
        self.assertIn("0.1.0", prerelease["action"])

    def test_validate_proposal_enforces_coupled_sync_delivery(self):
        head, key = "a" * 40, "M5-1e"
        checks = ["local", "ci", *tasks.DESKTOP, "release"]
        sync_ids = ("M4-1b", "M4-1c", "M4-1d", "M4-1e")
        rows = {
            key: dict(scope="发行", status="待验", requires=[], evidence_links=[], required_checks=checks),
            **{k: dict(scope="联机", status="通过", requires=[],
                       evidence_links=[f"records/{k}/{'1' * 64}.json"],
                       required_checks=["local", "ci", "service"]) for k in sync_ids},
        }
        approved = {k: {"task": k} for k in sync_ids}
        base_receipt = dict(schema=1, task=key, revision=head, base=head, dirty=False, scope="发行",
                            run_id="run", review_id="review", performed_by="runner", reviewed_by="owner",
                            reviewed_on="2026-12-29", artifact_sha256="c" * 64, support_sha256="d" * 64,
                            packages=dict.fromkeys(tasks.RELEASE_FILES, "e" * 64),
                            checks=[dict(id=name, status="passed", matched=1, sha256="f" * 64) for name in checks])
        with patch.object(tasks, "check_base"), patch.object(tasks, "source_state", return_value=(head, False)):
            for bad in (["M4-1b"], ["M4-1b", "M4-1e"], ["M4-1b", "M4-1c", "M4-1e"],
                        ["M4-1c", "M4-1e"], ["M4-1d", "M4-1e"]):
                snapshot = copy.deepcopy(rows)
                raw = json.dumps(base_receipt | {
                    "enabled": bad,
                    "coverage_sha256": tasks.coverage_digest(snapshot, bad, key),
                }).encode()
                with self.subTest(rejected=bad), self.assertRaisesRegex(ValueError, "incomplete sync delivery"):
                    tasks.validate_proposal(ROOT, head, snapshot, approved, {key: raw})
                self.assertEqual(snapshot, rows)
            for good in (["M4-1e"], ["M4-1b", "M4-1c", "M4-1d", "M4-1e"]):
                snapshot = copy.deepcopy(rows)
                raw = json.dumps(base_receipt | {
                    "enabled": good,
                    "coverage_sha256": tasks.coverage_digest(snapshot, good, key),
                }).encode()
                with self.subTest(accepted=good):
                    tasks.validate_proposal(ROOT, head, snapshot, approved, {key: raw})
                    self.assertEqual(snapshot[key]["status"], "通过")


if __name__ == "__main__":
    unittest.main()
