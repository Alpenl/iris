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

if __package__:
    from .iris_tasks import print_task, task_context, verify_evidence
else:
    from iris_tasks import print_task, task_context, verify_evidence

ROOT = Path(__file__).resolve().parents[1]


class TaskTests(unittest.TestCase):
    def test_fresh_session(self):
        def query(key, encoding="utf-8"):
            return subprocess.run([sys.executable, "-B", str(ROOT / "scripts/dev.py"), "task", key],
                                  cwd=ROOT / "docs", capture_output=True, text=True, encoding="utf-8",
                                  env=dict(os.environ, PYTHONIOENCODING=encoding))
        result = query("M3-2c")
        self.assertEqual(result.returncode, 0, result.stderr)
        row, = json.loads(result.stdout)["tasks"]
        self.assertEqual(row["features"], ["F22", "F28"])
        self.assertIn("V02", row["scenarios"])
        self.assertIn("WebDAV", row["scenarios"]["V02"]["action"])
        self.assertIn("M0-6g", row["requires"])
        self.assertNotIn("M3-2f", row["requires"])
        self.assertIn("PPTX", row["expected"])
        self.assertIn("linux-x11", row["required_checks"])
        self.assertEqual(json.loads(query("M3-2c", "cp1252").stdout)["tasks"], [row])
        self.assertEqual({r["id"] for r in json.loads(query("F40").stdout)["tasks"]},
                         {"M3-1b", "M3-1g", "M3-2j"})
        self.assertNotEqual(query("M0-99z").returncode, 0)
        ready = json.loads(query("ready").stdout)
        self.assertTrue(ready["manual_review_required"])
        self.assertIn("M3-2d", row["scenarios"]["V02"]["other_steps"])

    def test_public_preflight_is_stricter_than_an_experiment(self):
        revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
        payload = dict(schema=1, task="M0-4a", base=revision, revision=revision, dirty=False, scope="通用",
                       checks=[dict(id=k, status="passed", sha256="a"*64, matched=1) for k in ("local", "ci")],
                       artifact_sha256="d"*64, performed_by="dev", reviewed_by="owner", reviewed_on="2026-12-29",
                       review_id="review", run_id="local")
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "candidate.json"
            args = SimpleNamespace(id=payload["task"], base=revision, verify=None, verify_receipt=path)
            path.write_text(json.dumps(payload), encoding="utf-8")
            output = io.StringIO()
            with redirect_stdout(output):
                print_task(ROOT, args, (revision, False))
            self.assertEqual(json.loads(output.getvalue())["evidence"], "receipt_valid")
            for patch in ({"raw_log": "unexpected"}, {"reviewed_by": "Dev"}, {"artifact_sha256": ""},
                          {"scope": "桌面"}, {"reviewed_on": "2026-02-30"}, {"base": "0"*40}):
                args.base = patch.get("base", revision)
                path.write_text(json.dumps(payload | patch), encoding="utf-8")
                with self.subTest(patch=patch), self.assertRaisesRegex(ValueError, "IRIS-TEST-001"):
                    print_task(ROOT, args, (revision, False))

    def test_receipt_can_only_enter_manual_review(self):
        with tempfile.TemporaryDirectory() as tmp:
            args = SimpleNamespace(id="M0-4e", base="b" * 40, verify=Path(tmp) / "receipt.json")
            data = {"schema": 1, "task": args.id, "revision": "a" * 40, "base": args.base, "dirty": False,
                    "checks": [{"id": name, "status": "passed", "matched": 1, "sha256": "c" * 64}
                               for name in ("local", "ci")]}
            payload = json.dumps(data)
            args.verify.write_text(payload, encoding="utf-8")
            output = io.StringIO()
            with redirect_stdout(output):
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
