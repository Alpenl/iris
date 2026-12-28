"""Exercise publication with temporary Git trees, including interrupted and stale runs."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
import run_evidence as evidence  # noqa: E402


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        env = {key: value for key, value in os.environ.items() if not key.startswith(("GIT_", "GITHUB_"))}
        env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
        self.enterContext(patch.dict(os.environ, env, clear=True))
        self.git("init", "-q")
        (self.root / ".gitignore").write_text("target/\n")
        self.git("add", ".gitignore")
        self.commit()
        self.head = self.git("rev-parse", "HEAD")
        self.path = self.root / "target/jit-smoke.json"
        self.sidecar = self.path.with_name("jit-smoke.evidence.json")
        self.paths = {"jit-smoke": self.path}
        self.path.parent.mkdir()
        self.binary = self.path.parent / "iris"
        self.binary.write_bytes(b"synthetic host")
        self.plugins = {"iris.guides": "1" * 64, "iris.webdav": "2" * 64}
        self.result = {"plugins": [{"plugin": key, "content_sha256": value} for key, value in self.plugins.items()]}

    def git(self, *args):
        return subprocess.check_output(
            ["git", *args], cwd=self.root, text=True, encoding="utf-8", errors="replace"
        ).strip()

    def commit(self):
        self.git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                 "commit", "-qm", "fixture", "--allow-empty")

    def publish(self):
        with evidence.record_run(self.root, self.paths) as run:
            run.passed("jit-smoke", self.result, run.watch(self.binary), self.plugins)
        return evidence.load_evidence(self.path, "jit-smoke")

    def test_clean_and_dirty_local_sources_and_ci_identity(self):
        info, result = self.publish()
        self.assertEqual(result, self.result)
        self.assertEqual(info["result_sha256"], hashlib.sha256(self.path.read_bytes()).hexdigest())
        self.assertEqual(info["source_commit"], self.head)
        self.assertIs(info["source_dirty"], False)
        self.assertIsNone(info["run_id"])
        self.assertIsNone(info["run_attempt"])
        self.assertNotIn(str(self.root), self.sidecar.read_text())
        ci = dict(GITHUB_ACTIONS="true", GITHUB_RUN_ID="9001", GITHUB_RUN_ATTEMPT="2", GITHUB_SHA=self.head)
        with patch.dict(os.environ, ci):
            info, _ = self.publish()
            self.assertEqual((info["run_id"], info["run_attempt"]), ("9001", "2"))
        (self.root / "untracked").write_text("private data")
        info, _ = self.publish()
        self.assertIs(info["source_dirty"], True)
        self.assertNotIn("private data", self.sidecar.read_text())
        with patch.dict(os.environ, ci), self.assertRaisesRegex(ValueError, "unexpected-ci-source"):
            self.publish()

    def test_walk_keeps_observed_failures_but_invalidates_interrupted_results(self):
        kind = "behavior-walk"
        path = self.path.with_name("walk.json")
        sidecar = evidence.evidence_path(path)
        for status, reason in (("failed", "displayed-content"), ("skipped", "timeout")):
            with evidence.record_run(self.root, {kind: path}, "release") as run:
                raw = dict(status=status, reason=reason, platform=evidence.host()[0],
                           executable_sha256=run.watch(self.binary), fixtures={"sample.png": "4" * 64})
                run.behavior_walk(raw)
            record, saved = evidence.load_evidence(path, kind)
            self.assertEqual(record["status"], status)
            self.assertEqual(saved, raw)
            self.assertEqual(record["result_sha256"], evidence.file_sha256(path))
            for key, value in (("status", "passed"), ("reason", "other"), ("executable_sha256", "0" * 64),
                               ("fixtures", {}), ("source_commit", None), ("result_sha256", None)):
                evidence.write_json(sidecar, {**record, key: value})
                with self.subTest(key=key), self.assertRaises(ValueError):
                    evidence.load_evidence(path, kind)
            evidence.write_json(sidecar, record)
            path.write_bytes(b"{}")
            with self.assertRaisesRegex(ValueError, "digest mismatch"):
                evidence.load_evidence(path, kind)
        with self.assertRaises(TimeoutError), evidence.record_run(self.root, {kind: path}):
            raise TimeoutError("private")
        record, saved = evidence.load_evidence(path, kind)
        self.assertEqual((record["status"], record["reason"]), ("skipped", "timeout"))
        self.assertIsNone(saved)
        self.assertFalse(path.exists())

    def test_missing_checkout_and_untrusted_ci_cannot_keep_success(self):
        self.publish()
        with patch.dict(os.environ, GITHUB_ACTIONS="true", GITHUB_RUN_ID="sensitive", GITHUB_RUN_ATTEMPT="1"):
            with self.assertRaisesRegex(ValueError, "invalid-ci-identity"):
                self.publish()
        self.assertNotIn("sensitive", self.sidecar.read_text())
        self.assertFalse(self.path.exists())
        archive = self.root / "target"
        self.assertEqual(evidence.source_state(archive), (None, None))
        with self.assertRaisesRegex(ValueError, "source-unavailable"), evidence.record_run(archive, self.paths):
            self.fail("a nested source archive must not borrow the parent repository")
        info, result = evidence.load_evidence(self.path, "jit-smoke")
        self.assertEqual(info["status"], "failed")
        self.assertIsNone(info["source_commit"])
        self.assertIsNone(result)

    def test_change_after_launch_and_failure_priority(self):
        for mutation, expected in (
            (self.commit, "source-changed"),
            (lambda: self.binary.write_bytes(b"different bytes"), "input-changed"),
            (lambda: (self.root / "new-source").touch(), "source-changed"),
        ):
            head = self.git("rev-parse", "HEAD")
            with self.subTest(expected=expected), self.assertRaisesRegex(ValueError, expected):
                with evidence.record_run(self.root, self.paths) as run:
                    run.passed("jit-smoke", self.result, run.watch(self.binary), self.plugins)
                    mutation()
            info, result = evidence.load_evidence(self.path, "jit-smoke")
            self.assertEqual((info["source_commit"], info["reason"]), (head, expected))
            self.assertIsNone(result)
            self.assertFalse(self.path.exists())
        with self.assertRaises(subprocess.CalledProcessError) as failure:
            with evidence.record_run(self.root, self.paths):
                self.commit()
                raise subprocess.CalledProcessError(101, ["secret", str(self.root)])
        self.assertEqual(failure.exception.returncode, 101)
        self.assertNotIn("secret", self.sidecar.read_text())
        self.assertNotIn(str(self.root), self.sidecar.read_text())

    def test_incomplete_pair_and_interruption_never_leave_old_successes(self):
        self.paths["ignored-tests"] = self.path.with_name("ignored-tests.json")
        for path in self.paths.values():
            path.write_bytes(b"stale")
            evidence.evidence_path(path).write_bytes(b"stale")
        with self.assertRaises(KeyboardInterrupt):
            with evidence.record_run(self.root, self.paths) as run:
                for path in self.paths.values():
                    self.assertFalse(path.exists())
                    self.assertFalse(evidence.evidence_path(path).exists())
                run.passed("jit-smoke", self.result, run.watch(self.binary), self.plugins)
                raise KeyboardInterrupt
        for kind, path in self.paths.items():
            info, result = evidence.load_evidence(path, kind)
            self.assertEqual((info["status"], info["reason"]), ("failed", "interrupted"))
            self.assertIsNone(info["result_sha256"])
            self.assertIsNone(result)
        with self.assertRaisesRegex(ValueError, "incomplete-run"):
            self.publish()
        with evidence.record_run(self.root, self.paths) as run:
            run.passed("jit-smoke", self.result, run.watch(self.binary), self.plugins)
            run.skip_inventory()
        inventory = self.paths["ignored-tests"]
        info, result = evidence.load_evidence(inventory, "ignored-tests")
        self.assertEqual(info["status"], "skipped")
        self.assertIsNone(result)
        self.assertFalse(inventory.exists())

    def test_a_broken_companion_cannot_leave_the_other_case_green(self):
        self.publish()
        inventory = self.path.with_name("ignored-tests.json")
        evidence.evidence_path(inventory).mkdir()
        with self.assertRaises(ValueError), evidence.record_run(
                self.root, {"ignored-tests": inventory, **self.paths}):
            self.fail("invalid output must stop the run")
        self.assertFalse(self.sidecar.exists())
        self.assertFalse(self.path.exists())
        self.assertTrue(evidence.evidence_path(inventory).is_dir())

    def test_blob_substitution_missing_result_duplicate_keys_and_metadata_types(self):
        info, _ = self.publish()
        original = self.path.read_bytes()
        self.path.write_bytes(original + b" ")
        with self.assertRaisesRegex(ValueError, "digest mismatch"):
            evidence.load_evidence(self.path, "jit-smoke")
        self.path.unlink()
        with self.assertRaisesRegex(ValueError, "missing"):
            evidence.load_evidence(self.path, "jit-smoke")
        self.path.write_bytes(original)
        for key, value in (("schema", True), ("source_commit", "1234"), ("source_dirty", 0),
                           ("kind", "ignored-tests"), ("started_at", "2026-12-12"),
                           ("command", "iris /private"), ("run_attempt", "1"),
                           ("elapsed_seconds", float("inf")), ("executable_sha256", None),
                           ("fixtures", {"iris.guides": "3" * 64})):
            self.sidecar.write_text(json.dumps({**info, key: value}))
            with self.subTest(key=key), self.assertRaises(ValueError):
                evidence.load_evidence(self.path, "jit-smoke")
        self.sidecar.write_text('{"status":"failed",' + json.dumps(info)[1:])
        with self.assertRaisesRegex(ValueError, "duplicate"):
            evidence.load_evidence(self.path, "jit-smoke")
        self.sidecar.unlink()
        with self.assertRaises(FileNotFoundError):
            evidence.load_evidence(self.path, "jit-smoke")


if __name__ == "__main__":
    unittest.main()
