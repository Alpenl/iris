"""Exercise the offline maintenance CLI against disposable local Git objects only."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

CLI = [sys.executable, "-B", str(Path(__file__).with_name("dev.py").resolve()), "maintain"]
RECEIPT = hashlib.sha256(b"local run receipt").hexdigest()


class Repository(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.env = {k: v for k, v in os.environ.items() if not k.upper().startswith("GIT_")}
        self.env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1", GIT_ALLOW_PROTOCOL="",
                        GIT_AUTHOR_NAME="Fixture", GIT_COMMITTER_NAME="Fixture",
                        GIT_AUTHOR_EMAIL="fixture@example.invalid", GIT_COMMITTER_EMAIL="fixture@example.invalid")
        self.root = self.tmp / "local-checkout"
        self.root.mkdir()
        self.git("init", "-q", "-b", "work")
        self.base = self.commit({"crates/iris-core/src/player.rs": "fn value() -> bool { false }\n",
                                 "README.md": "The tutorial covers playbak.\n"})
        self.peer = self.tmp / "another-checkout"
        self.ledger = self.tmp / "private" / "records.sqlite"

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, env=self.env, stderr=subprocess.PIPE,
                                       timeout=20).decode("utf-8").strip()

    def commit(self, files):
        for path, body in files.items():
            target = self.root / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(body if isinstance(body, bytes) else body.encode())
        self.git("add", ".")
        self.git("commit", "-qm", "fixture")
        return self.git("rev-parse", "HEAD")

    def spawn(self, *args):
        return subprocess.Popen([*CLI, *map(str, args)], cwd=self.tmp, env=self.env, stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding="utf-8")

    def result(self, process, expected):
        stdout, stderr = process.communicate(timeout=30)
        self.assertEqual(process.returncode, expected, stderr + stdout)
        self.assertNotIn(str(self.tmp), stdout + stderr)
        report = json.loads(stdout)
        self.assertIs(report["external_actions"], False)
        self.assertTrue(report["manual_review_required"])
        return report

    def command(self, *args, expected=0):
        return self.result(self.spawn(*args), expected)


class Claims(Repository):
    def case(self, action, *args, issue=7):
        return [action, "--ledger", self.ledger, "--repo", "Alpenl/iris", "--issue", issue, *args]

    def claim(self, actor="writer", tree=None, issue=7):
        return self.case("claim", "--actor", actor, "--tree", tree or self.root, "--area", "player", issue=issue)

    def checkpoint(self, generation, *args, actor="writer", tree=None):
        return self.case("checkpoint", "--tree", tree or self.root, "--actor", actor,
                         "--generation", generation, "--receipt", RECEIPT, *args)

    def test_cross_process_claim_is_exclusive_and_a_different_issue_needs_its_own_checkout(self):
        self.git("worktree", "add", "-qb", "peer", self.peer)
        processes = [self.spawn(*self.claim(actor, tree)) for actor, tree in (("one", self.root), ("two", self.peer))]
        for process in processes:
            process.wait(timeout=30)
        self.assertEqual(sorted(p.returncode for p in processes), [0, 1])
        for process in processes:
            self.result(process, process.returncode)
        first = self.command(*self.case("status"))["current"]
        self.assertEqual(first["base"], self.base)
        in_use, free = (self.root, self.peer) if first["actor"] == "one" else (self.peer, self.root)
        self.command(*self.claim("another", in_use, issue=8), expected=1)
        other = self.command(*self.claim("another", free, issue=8))["current"]
        self.assertNotEqual(first["checkout"], other["checkout"])
        self.assertNotEqual(first["index_id"], other["index_id"])
        self.assertEqual(len(self.command(*self.case("status"))["history"]), 1)

    def test_transfer_keeps_the_patch_rejects_late_writes_and_checks_the_actual_file_list(self):
        initial = self.command(*self.claim())["current"]
        self.git("worktree", "add", "-qb", "stale", self.peer)
        name = "crates/iris-core/src/player.rs"
        head = self.commit({name: "fn value() -> bool { true }\n"})
        options = ["--stage", "handoff", "--file", name]
        self.command(*self.checkpoint(initial["generation"], "--stage", "handoff", "--file", "other"), expected=1)
        staged = self.command(*self.checkpoint(initial["generation"], *options))["current"]
        move = self.case("transfer", "--tree", self.root, "--peer", self.peer, "--actor", "writer",
                         "--to", "reader", "--generation", staged["generation"], "--receipt", RECEIPT)
        self.command(*move, expected=1)
        self.git("-C", self.peer, "switch", "-qc", "new-owner", head)
        (self.root / "pending").write_bytes(b"local edits")
        self.command(*move, expected=1)
        (self.root / "pending").unlink()
        entry = self.command(*move)["current"]
        self.assertEqual((entry["head"], entry["actor"]), (head, "reader"))
        self.assertEqual(staged["files_sha256"], entry["files_sha256"])
        self.command(*self.checkpoint(initial["generation"], *options), expected=1)
        self.command(*self.checkpoint(entry["generation"], *options), expected=1)
        delivered = self.command(*self.checkpoint(entry["generation"], "--stage", "delivered", "--file", name,
                                                   actor="reader", tree=self.peer))["current"]
        self.assertEqual(delivered["base"], self.base)
        self.assertEqual(delivered["stage"], "delivered")
        self.assertEqual(len(self.command(*self.case("status"))["history"]), 4)
        self.command(*self.claim(), expected=1)
        reopened = self.command(*self.claim(), "--after", delivered["generation"])["current"]
        self.assertGreater(reopened["generation"], delivered["generation"])
        self.command(*self.checkpoint(initial["generation"], *options), expected=1)
        self.assertEqual(self.git("status", "--porcelain"), "")

    def test_waiting_run_needs_its_own_receipt_before_handoff(self):
        first = self.command(*self.claim())["current"]
        with subprocess.Popen([sys.executable, "-B", "-c", "import sys; sys.stdin.read()"],
                              stdin=subprocess.PIPE, env=self.env) as probe:
            pending = self.command(*self.checkpoint(first["generation"], "--stage", "waiting",
                                                     "--pending", "probe-a", probe.pid))["current"]
            self.assertIn("probe-a", pending["outstanding"])
            ready = self.checkpoint(pending["generation"], "--stage", "handoff")
            if pending["outstanding"]["probe-a"]["status"] == "observed":
                self.command(*ready, "--resolved", "probe-a", RECEIPT, expected=1)
            probe.communicate(timeout=15)
        self.command(*ready, expected=1)
        self.command(*ready, "--resolved", "probe-b", RECEIPT, expected=1)
        self.command(*ready, "--resolved", "probe-a", "missing", expected=1)
        saved = self.command(*ready, "--resolved", "probe-a", RECEIPT)["current"]
        self.assertEqual(saved["resolved"], {"probe-a": RECEIPT})
        self.assertEqual(saved["outstanding"], {})

    def test_database_in_a_checkout_bad_state_and_links_cannot_be_overwritten(self):
        self.ledger = self.root / "local.sqlite"
        self.command(*self.claim(), expected=1)
        self.assertFalse(self.ledger.exists())
        self.ledger = self.tmp / "local.sqlite"
        self.ledger.touch()
        self.command(*self.claim(), expected=1)
        self.assertEqual(self.ledger.stat().st_size, 0)
        original = b"invalid input from another process"
        self.ledger.write_bytes(original)
        self.command(*self.claim(), expected=1)
        self.assertEqual(self.ledger.read_bytes(), original)
        if os.name != "nt":
            target = self.ledger
            self.ledger = self.tmp / "linked"
            self.ledger.symlink_to(target)
            self.command(*self.claim(), expected=1)
            self.assertEqual(target.read_bytes(), original)


if __name__ == "__main__":
    unittest.main()
