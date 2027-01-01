"""Exercise the offline maintenance CLI against disposable local Git objects only."""

from copy import deepcopy
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

if __package__:
    from .test_ci_summary import run_record
else:
    from test_ci_summary import run_record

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


class Preflight(Repository):
    def inspect(self, changes, expected=1):
        previous = self.git("rev-parse", "HEAD")
        head = self.commit(changes)
        return self.command("preflight", "--tree", self.root, "--base", previous, "--head", head,
                            expected=expected)

    def test_classify_readonly_git_objects_and_disallow_execution_via_docs(self):
        fixes = self.inspect({"crates/iris-core/src/player.rs": "fn value() -> bool { true }\n"}, expected=0)
        self.assertEqual(fixes["risk"], "ordinary")
        self.assertEqual(fixes["scopes"], ["iris-core"])
        self.assertEqual(fixes["next"], "isolated-validation")
        typo = self.inspect({"README.md": "The tutorial covers playback.\n"}, expected=0)
        self.assertEqual(typo["risk"], "erratum-candidate")
        self.assertNotEqual(typo["change_sha256"], fixes["change_sha256"])
        self.assertEqual(typo["plan"], "scripts")
        for path, body, reason in (
            ("README.md", "Run the next step.\n```sh\nrun-private-command\n```\n", "documentation"),
            ("docs/TASKS.md", "Change the accepted scope.", "rules-or-evidence"),
            (".github/workflows/demo.yml", "on: push", "automation"),
            ("crates/iris-app/Cargo.toml", "[dependencies]\n", "dependencies"),
            ("crates/iris-core/src/player.rs", "fn value() { std::process::Command::new(\"x\"); }", "sensitive-source"),
            ("apps/desktop/src/ui/unknown.rs", b"\x7fELF\0\xff", "binary"),
            ("scripts/fixtures/golden.png", b"image", "rules-or-evidence"),
            ("other.txt", "contents", "unclassified"),
        ):
            with self.subTest(path=path):
                result = self.inspect({path: body})
                self.assertIn(reason, result["reasons"])
                self.assertNotIn("run-private-command", json.dumps(result))
                self.assertNotIn(path, json.dumps(result))
                self.assertEqual(result["next"], "owner-before-execution")
        self.assertEqual(self.git("status", "--porcelain"), "")

    def test_both_sides_of_renames_and_integration_are_checked(self):
        base = self.commit({"docs/GOVERNANCE.md": "The original policy.\n"})
        self.git("mv", "docs/GOVERNANCE.md", "README.fr.md")
        self.git("commit", "-qm", "move")
        head = self.git("rev-parse", "HEAD")
        moved = self.command("preflight", "--tree", self.root, "--base", base, "--head", head, expected=1)
        self.assertEqual(len(moved["files"]), 2)
        self.assertIn("rules-or-evidence", moved["reasons"])
        patch = self.commit({"README.md": "The tutorial covers playback.\n"})
        bogus = self.commit({".github/workflows/other.yml": "on: push"})
        result = self.git("commit-tree", f"{bogus}^{{tree}}", "-p", head, "-p", patch, "-m", "simulation")
        preview = self.command("preflight", "--tree", self.root, "--base", head, "--head", patch,
                               "--integration", result, expected=1)
        self.assertIn("integration-drift", preview["reasons"])
        self.assertIn("automation", preview["reasons"])
        self.command("preflight", "--tree", self.root, "--base", head, "--head", patch,
                     "--integration", bogus, expected=1)

    def test_link_correction_requires_a_real_local_target_and_unmodified_context(self):
        self.commit({"docs/read.md": "Public guide\n", "README.md": "See [guide](docs/readx.md).\n"})
        fixed = self.inspect({"README.md": "See [guide](docs/read.md).\n"}, expected=0)
        self.assertEqual(fixed["risk"], "erratum-candidate")
        self.inspect({"README.md": "See [guide](docs/readzz.md).\n"})
        self.inspect({"README.md": "See [guide](https://example.invalid/).\n"})
        self.commit({"README.md": "```\nThe tutorial covers playbak.\n```\n"})
        self.inspect({"README.md": "```\nThe tutorial covers playback.\n```\n"})
        self.command("preflight", "--tree", self.root, "--base", self.base, "--head", "HEAD", expected=1)


def sha(text):
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def grant(actor, scope, action):
    return dict(actor=actor, scope=scope, action=action, starts=1, expires=int(time.time()) + 3600,
                approved_by="owner", backup="second", receipt_sha256=sha(action + scope))


class Review(Repository):
    def prepare(self, *, ui=False, ordinary=False):
        path = ("apps/desktop/src/ui/seek.rs" if ui else "crates/iris-core/src/player.rs" if ordinary
                else "README.md")
        edit = "fn value() -> bool { true }\n" if ui or ordinary else "The tutorial covers playback.\n"
        self.head = self.commit({path: edit})
        self.result_sha = self.git("commit-tree", f"{self.head}^{{tree}}", "-p", self.base, "-p", self.head, "-m", "simulation")
        self.refs = ["--tree", self.root, "--base", self.base, "--head", self.head, "--integration", self.result_sha]
        preview = self.command("preflight", *self.refs)
        scope, = preview["scopes"]
        target = dict(repo="alpenl/iris", branch="codex/iris-next", pr=7, base=self.base, head=self.head,
                      integration=self.result_sha, queue=[])
        self.record = dict(target=target, change_sha256=preview["change_sha256"], draft=False, unresolved=0,
                           gaps=[], performed_by="executor", authors=["writer"], patch=None, regression=None,
                           reviews=[dict(actor="inspector", scope=scope, sha256=sha("inspection"))], visual=None,
                           checks=dict(run=99, attempt=1, revision=self.result_sha, event="pull_request",
                                       documentation="success", needs=run_record("pull_request", preview["plan"]),
                                       sha256=sha("ci")))
        self.control = dict(repo="alpenl/iris", grants=[grant("inspector", scope, "review"),
                                                       grant("queue-bot", "pr-7", "queue")], withdrawn=[],
                            review=dict(target=target, erratum_sha256=preview["change_sha256"], source=None,
                                        queue_actor="queue-bot", golden=None))
        if ordinary or ui:
            def trial(revision, old=False, test="seek"):
                return dict(revision=revision, case=test, input_sha256=sha("same-input"),
                            expectation_sha256=sha("independent-expectation"), platform="linux-wayland",
                            command_sha256=sha(test), status="assertion-failed" if old else "passed",
                            matched=1, exit_code=1 if old else 0, sha256=sha(revision + test))
            self.record["regression"] = dict(old=trial(self.base, old=True), fixed=trial(self.head),
                                               integrated=trial(self.result_sha),
                                               adjacent=[trial(self.result_sha, test="neighbor")])

    def review(self, expected=1, record=None, policy=None, refs=None, freeze=True):
        control = deepcopy(policy or self.control)
        evidence, trusted = self.tmp / "record.json", self.tmp / "operator.json"
        evidence.write_text(json.dumps(record or self.record), encoding="utf-8")
        if freeze:
            control["review"]["record_sha256"] = hashlib.sha256(evidence.read_bytes()).hexdigest()
        trusted.write_text(json.dumps(control), encoding="utf-8")
        return self.command("review", *(refs or self.refs), "--repo", "Alpenl/iris", "--pr", 7, "--branch",
                            "codex/iris-next", "--record", evidence, "--policy", trusted, expected=expected)

    def test_only_the_exact_reviewed_erratum_can_reach_a_queue_preview(self):
        self.prepare()
        ready = self.review(expected=0)
        self.assertTrue(ready["queue_preview"])
        self.assertEqual(ready["next"], "recheck-before-queue")
        for key, value in (("draft", True), ("unresolved", 1), ("gaps", ["missing-platform"]),
                           ("authors", ["Inspector"]), ("performed_by", "inspector"),
                           ("change_sha256", sha("different"))):
            with self.subTest(key=key):
                self.review(record=dict(self.record, **{key: value}))
        for field, value in (("expires", 1), ("scope", "other"), ("approved_by", "inspector")):
            bad = deepcopy(self.control)
            bad["grants"][0][field] = value
            self.review(policy=bad)
        self.review(policy=dict(self.control, withdrawn=["INSPECTOR"]))
        self.review(policy=dict(self.control, withdrawn=["queue-bot"]))
        self.review(policy=dict(self.control, review=dict(self.control["review"], erratum_sha256=None)))
        self.review(policy=dict(self.control, review=dict(self.control["review"], record_sha256=sha("other"))), freeze=False)
        for key in ("head", "base", "integration", "queue", "branch", "pr"):
            self.review(record=dict(self.record, target=dict(self.record["target"], **{key: "other"})))
        for key, value in (("documentation", "skipped"), ("revision", self.head), ("attempt", False),
                           ("needs", run_record("pull_request", "docs"))):
            self.review(record=dict(self.record, checks=dict(self.record["checks"], **{key: value})))
        broken = deepcopy(self.record)
        del broken["checks"]["needs"]["macos"]
        self.review(record=broken)
        self.assertEqual(self.git("rev-parse", "HEAD"), self.head)
        self.assertEqual(self.git("tag"), "")

    def test_adoption_or_rewrite_requires_authorship_and_an_actual_behavior_failure(self):
        self.prepare(ordinary=True)
        original = dict(author="writer", revision=self.head)
        self.control["review"]["source"] = original
        self.review()  # cannot ignore the existing patch
        self.record["patch"] = dict(original, mode="adopted", replay_sha256=sha("existing"))
        ready = self.review(expected=0)
        self.assertFalse(ready["queue_preview"])
        self.assertEqual(ready["next"], "module-maintainer")
        self.assertEqual(ready["attribution"]["mode"], "adopted")
        for key, value in (("status", "compile-error"), ("status", "skipped"), ("matched", 0),
                           ("status", "timeout"), ("exit_code", 0), ("revision", self.head),
                           ("case", "other"), ("input_sha256", sha("changed")), ("platform", "linux-x11")):
            bad = deepcopy(self.record)
            bad["regression"]["old"][key] = value
            self.review(record=bad)
        self.review(record=dict(self.record, regression=dict(self.record["regression"], adjacent=[])))
        self.review(record=dict(self.record, authors=["unrelated"]))
        self.record["patch"]["mode"] = "rewritten"
        self.review()
        self.record["authors"].append("editor")
        self.review()  # rewriting must identify a different revision
        other = self.commit({"README.md": "Another proposal.\n"})
        other = self.git("commit-tree", f"{other}^{{tree}}", "-p", self.base, "-m", "original")
        self.record["patch"]["revision"] = self.control["review"]["source"]["revision"] = other
        self.assertEqual(self.review(expected=0)["attribution"]["mode"], "rewritten")

    def test_visual_restoration_needs_every_desktop_and_cannot_replace_the_golden(self):
        self.prepare(ui=True)
        self.review()
        def capture(platform, stage):
            return {key: sha(platform + stage + key) for key in ("screen", "layout", "keyboard", "focus", "reader")}
        platforms = ("windows", "macos", "linux-x11", "linux-wayland")
        golden = {p: capture(p, "target") for p in platforms}
        self.control["review"]["golden"] = golden
        self.record["visual"] = {p: {"before": capture(p, "original"), "after": deepcopy(golden[p])} for p in platforms}
        self.assertEqual(self.review(expected=0)["next"], "module-maintainer")
        self.record["visual"]["linux-wayland"]["after"]["keyboard"] = sha("new-order")
        self.assertIn("product", self.review()["reason"])
        del self.record["visual"]["linux-wayland"]
        self.review()


if __name__ == "__main__":
    unittest.main()
