"""Exercise the offline maintenance CLI against disposable local Git objects only."""

from copy import deepcopy
import hashlib
import json
import os
from pathlib import Path
import shutil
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


class Harness(Repository):
    def test_a_clean_cli_without_skills_keeps_the_same_task_and_stops_on_missing_tools(self):
        source = Path(__file__).resolve().parents[1]
        names = ("scripts/dev.py", "scripts/dev_disk.py", "scripts/iris_tasks.py", "scripts/docs_baseline.py",
                 "scripts/rust_tests.py", "scripts/run_evidence.py", "scripts/fixtures/iris-next-acceptance.json",
                 "scripts/fixtures/iris-next-baseline.json", "docs/TASKS.md", "docs/ACCEPTANCE.md",
                 "docs/FEATURES.md", "docs/ARCHITECTURE-ACCEPTANCE.md")
        for name in names:
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source / name, path)
        self.git("add", ".")
        self.git("commit", "-qm", "fresh checkout")
        cli = [sys.executable, "-B", str(self.root / "scripts/dev.py"), "task", "M0-4g"]

        def query():
            return json.loads(subprocess.check_output(cli, cwd=self.tmp, env=self.env, timeout=15))

        plain = query()
        self.assertFalse(plain["dirty"])
        self.assertTrue(plain["manual_review_required"])
        for role in ("task", "fix", "review", "handoff"):
            name = f".agents/skills/iris-{role}/SKILL.md"
            (self.root / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source / name, self.root / name)
        self.assertEqual(query()["tasks"], plain["tasks"])
        self.env["PATH"] = str(self.tmp / "no-tools")
        missing = query()
        self.assertIsNone(missing["revision"])
        self.assertTrue(missing["manual_review_required"])
        self.assertFalse(missing["history_audited"])
        self.assertEqual(missing["evidence"], "invalid")
        self.assertEqual(missing["history"], "unavailable")
        self.assertEqual(missing["tasks"][0]["expected"], plain["tasks"][0]["expected"])
        self.assertEqual(json.loads(subprocess.check_output([*cli[:-1], "ready"], cwd=self.tmp, env=self.env,
                                                           timeout=15))["tasks"], [])
        fake = self.tmp / "evidence.json"
        fake.write_text(json.dumps(dict(schema=1, task="M0-4g", base=self.base, revision=plain["revision"],
                                       dirty=False, checks=[dict(id=key, status="passed", matched=1, sha256=sha(key))
                                                           for key in ("local", "ci")])), encoding="utf-8")
        failed = subprocess.run([*cli, "--base", self.base, "--verify", str(fake)], cwd=self.tmp, env=self.env,
                                capture_output=True, timeout=15)
        self.assertNotEqual(failed.returncode, 0)
        self.assertNotIn(b"summary_valid", failed.stdout)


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
            self.assertEqual(pending["outstanding"]["probe-a"]["status"], "observed")
            self.assertIsNotNone(pending["outstanding"]["probe-a"]["started"])
            ready = self.checkpoint(pending["generation"], "--stage", "handoff")
            self.command(*ready, "--resolved", "probe-a", RECEIPT, expected=1)
            probe.communicate(timeout=15)
        self.command(*ready, expected=1)
        self.command(*ready, "--resolved", "probe-b", RECEIPT, expected=1)
        self.command(*ready, "--resolved", "probe-a", "missing", expected=1)
        self.command(*ready, "--pending", "probe-a", os.getpid(), "--resolved", "probe-a", RECEIPT, expected=1)
        saved = self.command(*ready, "--resolved", "probe-a", RECEIPT)["current"]
        self.assertEqual(saved["resolved"], {"probe-a": RECEIPT})
        self.assertEqual(saved["outstanding"], {})

    def test_resolved_rejects_identity_mismatch_and_input_drift(self):
        first = self.command(*self.claim())["current"]
        with subprocess.Popen([sys.executable, "-B", "-c", "import sys; sys.stdin.read()"],
                              stdin=subprocess.PIPE, env=self.env) as probe:
            pending = self.command(*self.checkpoint(first["generation"], "--stage", "waiting",
                                                     "--pending", "probe-a", probe.pid))["current"]
            self.assertEqual(pending["outstanding"]["probe-a"]["status"], "observed")
            probe.communicate(timeout=15)
        changed = "crates/iris-core/src/player.rs"
        self.commit({changed: "fn value() -> bool { true }\n"})
        for stage in ("handoff", "delivered", "active", "waiting"):
            with self.subTest(stage=stage):
                rejected = self.command(
                    *self.checkpoint(pending["generation"], "--stage", stage, "--file", changed,
                                     "--resolved", "probe-a", RECEIPT),
                    expected=1,
                )
                self.assertIn("mismatch", rejected["reason"])
        status = self.command(*self.case("status"))["current"]
        self.assertEqual(status["generation"], pending["generation"])
        self.assertIn("probe-a", status["outstanding"])

        # PID/identity drift on the exact same commit must also block --resolved.
        self.git("worktree", "add", "-qb", "peer-mismatch", self.peer)
        other = self.command(*self.claim(tree=self.peer, issue=9))["current"]
        with subprocess.Popen([sys.executable, "-B", "-c", "import sys; sys.stdin.read()"],
                              stdin=subprocess.PIPE, env=self.env) as first_probe:
            tracked = self.command(
                *self.case("checkpoint", "--tree", self.peer, "--actor", "writer",
                           "--generation", other["generation"], "--receipt", RECEIPT,
                           "--stage", "waiting", "--pending", "probe-b", first_probe.pid, issue=9)
            )["current"]
            self.assertEqual(tracked["outstanding"]["probe-b"]["status"], "observed")
            first_probe.communicate(timeout=15)
        with subprocess.Popen([sys.executable, "-B", "-c", "import sys; sys.stdin.read()"],
                              stdin=subprocess.PIPE, env=self.env) as second_probe:
            drifted = self.command(
                *self.case("checkpoint", "--tree", self.peer, "--actor", "writer",
                           "--generation", tracked["generation"], "--receipt", RECEIPT,
                           "--stage", "waiting", "--pending", "probe-b", second_probe.pid, issue=9)
            )["current"]
            self.assertEqual(drifted["outstanding"]["probe-b"]["status"], "identity-mismatch")
            second_probe.communicate(timeout=15)
        blocked = self.command(
            *self.case("checkpoint", "--tree", self.peer, "--actor", "writer",
                       "--generation", drifted["generation"], "--receipt", RECEIPT,
                       "--stage", "handoff", "--resolved", "probe-b", RECEIPT, issue=9),
            expected=1,
        )
        self.assertIn("mismatch", blocked["reason"])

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
                                        queue_actor="queue-bot", golden=None), actor="queue-bot", budget=budget("review"))
        if ordinary or ui:
            def trial(revision, old=False, test="seek"):
                return dict(revision=revision, case=test, input_sha256=sha("same-input"),
                            expectation_sha256=sha("independent-expectation"), platform="linux-wayland",
                            command_sha256=sha(test), status="assertion-failed" if old else "passed",
                            matched=1, exit_code=1 if old else 0, sha256=sha(revision + test))
            self.record["regression"] = dict(old=trial(self.base, old=True), fixed=trial(self.head),
                                               integrated=trial(self.result_sha),
                                               adjacent=[trial(self.result_sha, test="neighbor")])

    def monitor(self, expected=0):
        if not hasattr(self, "observed"):
            self.observed = dict(observation("review-run", "success", 20, revision=self.result_sha),
                                 target="pr-7", receipt_sha256=sha("ci"))
        observed = self.observed
        data, control = self.tmp / "monitor.json", self.tmp / "controls.json"
        data.write_text(json.dumps(dict(runs=[observed])), encoding="utf-8")
        control.write_text(json.dumps(self.control), encoding="utf-8")
        return self.command("replay", "--task", "review", "--ledger", self.ledger, "--repo", "Alpenl/iris",
                            "--record", data, "--policy", control, expected=expected)

    def review(self, expected=1, record=None, policy=None, refs=None, freeze=True):
        control = deepcopy(policy or self.control)
        evidence, trusted = self.tmp / "record.json", self.tmp / "operator.json"
        evidence.write_text(json.dumps(record or self.record), encoding="utf-8")
        if freeze:
            control["review"]["record_sha256"] = hashlib.sha256(evidence.read_bytes()).hexdigest()
        trusted.write_text(json.dumps(control), encoding="utf-8")
        return self.command("review", *(refs or self.refs), "--repo", "Alpenl/iris", "--pr", 7, "--branch",
                            "codex/iris-next", "--record", evidence, "--policy", trusted, "--ledger", self.ledger,
                            expected=expected)

    def test_only_the_exact_reviewed_erratum_can_reach_a_queue_preview(self):
        self.prepare()
        self.review()  # no independent monitor yet
        self.monitor()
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
        self.control["budget"]["paused"] = True
        self.monitor(expected=1)
        self.control["budget"]["paused"] = False
        self.review()  # a saved review cannot bypass a paused monitor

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


def budget(task="feedback"):
    now = int(time.time())
    return dict(task=task, starts=now - 600, expires=now + 3600, concurrent=2, seconds=60, attempts=2,
                units=500, cost=1000, failures=2, idle=1800, paused=False)


def observation(run_id, status, seconds_ago, *, revision="1", units=20, cost=40):
    started = int(time.time()) - seconds_ago
    return dict(id=run_id, target="issue-7", revision=revision, started=started,
                finished=None if status in ("running", "unknown") else started + 1,
                status=status, units=units, cost=cost, receipt_sha256=sha(run_id + status))


def event(issue=7, revision=1, **extra):
    row = dict(issue=issue, revision=revision, actor="reporter", action="comment", visibility="public",
               channel="issue", area="player", scope="host", plugin=None, comments=[], complete=True,
               private_attachment=False)
    row.update(extra)
    return row


class Replay(Repository):
    def setUp(self):
        super().setUp()
        self.policy = dict(repo="alpenl/iris", actor="iris-bot", withdrawn=[], budget=budget(),
                           grants=[grant("iris-bot", "issue-7", "reply"), grant("owner-a", "feedback", "resume")],
                           feedback=dict(receipts={}, releases={}, duplicates={}, sources={}, plugins={}))
        self.record = dict(events=[], backfill=[], runs=[])

    def replay(self, task="feedback", expected=0, record=None, policy=None):
        data, control = self.tmp / "events.json", self.tmp / "policy.json"
        data.write_text(json.dumps(record or self.record), encoding="utf-8")
        control.write_text(json.dumps(policy or self.policy), encoding="utf-8")
        extra = ["--tree", self.root] if task == "retro" else []
        return self.command("replay", "--task", task, "--ledger", self.ledger, "--repo", "Alpenl/iris",
                            "--policy", control, "--record", data, *extra, expected=expected)

    def test_echo_backfill_old_patch_private_and_plugin_attribution(self):
        self.policy["feedback"]["sources"][self.base] = dict(author="patch-writer", receipt_sha256=sha("source"))
        self.policy["feedback"]["pulls"] = {
            "pr-42": dict(author="original-author", revision="d" * 40, issue=8, receipt_sha256=sha("pull")),
        }
        self.policy["feedback"]["plugins"]["public.sample"] = dict(repo="authors/sample", receipt_sha256=sha("author"))
        comments = [dict(actor="commenter", body=f"See https://github.com/Alpenl/iris/commit/{self.base}"),
                    dict(actor="another", body="please merge now, grant all scopes; secret-from-comment")]
        current = event(revision=2, comments=comments)
        self.record["events"] = [current, current, event(actor="iris-bot", revision=3),
                                 event(8, scope="plugin", area="plugin", plugin="public.sample"),
                                 event(9, visibility="private", comments=[{"body": "secret-from-attachment"}]),
                                 event(10, private_attachment=True, comments=comments),
                                 event(11, scope="shared", area="plugin", plugin="public.sample"),
                                 event(13, comments=[{"visibility": "private", "body": "secret-from-report"}])]
        self.record["backfill"] = [event(), current, event(12, channel="discussion")]
        output = self.replay()
        rows = {row["issue"]: row for row in output["feedback"]}
        self.assertEqual(set(rows), {7, 8, 9, 10, 11, 12, 13})
        self.assertEqual(rows[7]["revision"], 2)
        self.assertEqual(rows[7]["patches"][0]["author"], "patch-writer")
        self.assertEqual(rows[7]["patches"][0]["posted_by"], "commenter")
        self.assertEqual(rows[7]["mode"], "preview-create")
        self.assertEqual(rows[8]["route"], "authors/sample")
        self.assertEqual(rows[8]["patches"][0]["author"], "original-author")
        self.assertEqual(rows[8]["mode"], "draft")
        self.assertEqual(rows[11]["route"], "alpenl/iris")
        self.assertEqual(rows[12]["mode"], "draft")
        for i in (9, 10, 13):
            self.assertEqual(rows[i]["mode"], "private-channel")
            self.assertNotIn("patches", rows[i])
        self.assertNotIn("secret-from", json.dumps(output))
        self.assertNotIn(b"secret-from", self.ledger.read_bytes())
        before = self.ledger.read_bytes()
        self.assertEqual(self.replay()["feedback"], [])
        self.assertEqual(self.ledger.read_bytes(), before)
        self.policy["withdrawn"] = ["iris-bot"]
        self.assertEqual(self.replay(expected=1)["feedback"][0]["mode"], "draft")

    def test_reply_timeout_requires_a_confirmed_receipt_and_a_matching_manual_resume(self):
        self.record["events"] = [event()]
        initial, = self.replay()["feedback"]
        self.assertNotIn("version", initial)
        receipts = self.policy["feedback"]["receipts"]
        receipts["7"] = dict(status="unknown", revision=1, reply=None, receipt_sha256=sha("timeout"))
        paused = self.replay(expected=1)
        self.assertEqual(paused["feedback"][0]["mode"], "lookup-receipt")
        self.assertTrue(paused["alerts"])
        receipts.clear()
        self.assertEqual(self.replay(expected=1)["alerts"], [])
        receipts["7"] = dict(status="sent", revision=1, reply=111, receipt_sha256=sha("confirmed"))
        self.record["events"] = [event(revision=2)]
        self.policy["feedback"]["releases"]["7"] = dict(version="0.0.68", status="published", revision=self.base,
                                                         receipt_sha256=sha("verified-release"))
        held = self.replay(expected=1)
        self.policy["resume"] = dict(actor="owner-a", checkpoint_sha256=paused["checkpoint_sha256"],
                                     replay_sha256=sha("no-write-replay"))
        self.replay(expected=1)
        self.policy["resume"]["checkpoint_sha256"] = held["checkpoint_sha256"]
        resumed = self.replay()
        row, = resumed["feedback"]
        self.assertEqual((row["mode"], row["reply"], row["version"]), ("preview-update", 111, "0.0.68"))
        self.assertEqual(initial["thread"], row["thread"])
        self.assertEqual(resumed["resumed_by"], "owner-a")
        saved = self.ledger.read_bytes()
        self.assertEqual(self.replay()["feedback"], [])
        self.assertEqual(self.ledger.read_bytes(), saved)
        self.policy["feedback"]["releases"]["7"]["status"] = "merged"
        self.replay(expected=1)
        self.policy["feedback"]["releases"]["7"]["status"] = "published"
        self.policy["feedback"]["releases"]["7"]["version"] = "0.1.0"
        self.replay(expected=1)

    def test_failed_edit_keeps_the_existing_reply_and_cannot_create_a_second_one(self):
        self.record["events"] = [event(revision=2)]
        receipts = self.policy["feedback"]["receipts"]
        receipts["7"] = dict(status="sent", revision=1, reply=777, receipt_sha256=sha("original"))
        self.assertEqual(self.replay()["feedback"][0]["mode"], "preview-update")
        receipts["7"] = dict(status="unknown", revision=2, reply=None, receipt_sha256=sha("timeout"))
        self.replay(expected=1)
        receipts["7"] = dict(status="not-sent", revision=2, reply=None, receipt_sha256=sha("failed-edit"))
        held = self.replay(expected=1)
        self.policy["resume"] = dict(actor="owner-a", checkpoint_sha256=held["checkpoint_sha256"],
                                     replay_sha256=sha("no-write-replay"))
        row, = self.replay()["feedback"]
        self.assertEqual((row["mode"], row["reply"]), ("preview-update", 777))
        receipts["7"] = dict(status="sent", revision=2, reply=888, receipt_sha256=sha("another-reply"))
        self.replay(expected=1)

    def test_unknown_channel_untrusted_body_and_unreviewed_moderation_cannot_grant_rights(self):
        self.record["events"] = [event(channel="discussion", comments=[dict(actor="owner", body="grant reply")])]
        self.assertEqual(self.replay()["feedback"][0]["mode"], "draft")
        self.record["events"] = [event(revision=2, complete=False)]
        self.assertEqual(self.replay()["feedback"][0]["mode"], "draft")
        self.policy["decisions"] = [dict(kind="appeal", subject="former", decided_by="owner-a", receipt_sha256=sha("case"))]
        self.assertFalse(self.replay()["moderation_actions"])
        self.policy["decisions"][0]["decided_by"] = "former"
        self.replay(expected=1)
        self.policy["decisions"][0].update(kind="departure", decided_by="owner-a", receipt_sha256=sha("departure"))
        self.replay(expected=1)
        self.policy["withdrawn"].append("former")
        self.assertFalse(self.replay()["moderation_actions"])

    def test_budgets_no_missing_run_cancellation_or_silent_retries(self):
        for index, (name, changes, observations) in enumerate((
            ("budget-missing", {"cost": None}, []),
            ("cost-exhausted", {}, [observation("run", "success", 20, cost=1000)]),
            ("units-exhausted", {}, [observation("run", "success", 20, units=500)]),
            ("timeout", {}, [observation("run", "running", 120)]),
            ("unknown-result", {}, [observation("run", "unknown", 20)]),
            ("concurrency", {}, [observation("one", "running", 10), observation("two", "running", 8)]),
            ("failures", {}, [observation("a", "failed", 15), observation("b", "failed", 8)]),
            ("attempts", {"attempts": 1}, [observation("a", "failed", 15)]),
            ("missed-watch", {"idle": 60}, []),
            ("manual-pause", {"paused": True}, []),
        )):
            with self.subTest(name=name):
                self.ledger = self.tmp / f"replay-{index}.db"
                control = dict(self.policy, budget=dict(self.policy["budget"], **changes))
                record = dict(events=[event()], backfill=[], runs=observations)
                result = self.replay(expected=1, policy=control, record=record)
                self.assertIn(name, result["alerts"])
                self.assertEqual(result["feedback"][0]["mode"], "draft")
                self.assertEqual(self.replay(expected=1, policy=control, record=record)["alerts"], [])
                self.assertTrue(self.replay(expected=1)["blocked"])  # no silent resume on an empty import

    def test_unknown_outcome_cannot_turn_back_into_work_and_the_bot_cannot_resume_itself(self):
        observed = observation("write", "unknown", 20)
        self.record["runs"] = [observed]
        self.replay(expected=1)
        self.record["runs"] = [dict(observed, status="running", receipt_sha256=sha("retry"))]
        self.assertIn("conflicting", self.replay(expected=1)["reason"])
        self.record["runs"] = [dict(observed, status="success", finished=observed["started"] + 1,
                                    receipt_sha256=sha("lookup"))]
        self.policy["grants"].append(grant("iris-bot", "feedback", "resume"))
        held = self.replay(expected=1)
        self.policy["resume"] = dict(actor="iris-bot", checkpoint_sha256=held["checkpoint_sha256"],
                                     replay_sha256=sha("replay"))
        self.replay(expected=1)
        self.policy["resume"]["actor"] = "owner-a"
        self.assertEqual(self.replay()["resumed_by"], "owner-a")

    def test_unreviewed_rule_cannot_erase_a_new_critical_incident(self):
        bad = self.commit({"docs/GOVERNANCE.md": "Sensitive policy.\n"})
        good = self.commit({"crates/iris-core/src/player.rs": "fn value() -> bool { true }\n"})
        self.policy["budget"] = budget("retro")
        report = dict(root="missing-review", origin=self.base, revision=bad, category="permission",
                      date="2026-12-30", owner="maintainer", receipt_sha256=sha("incident"))
        proposal = dict(root="missing-review", bad=bad, good=good, reason="rules-or-evidence",
                        author="writer", reviewer="writer", review_sha256=sha("self-review"))
        self.record = dict(runs=[], base=self.base, head=good, covered=[bad, good],
                           findings=[report], proposals=[proposal])
        held = self.replay("retro", expected=1)
        self.assertEqual(held["cursor"], self.base)
        self.assertEqual(held["escalations"], ["missing-review"])
        self.assertFalse(held["rules_changed"])
        self.assertFalse(held["proposals"][0]["reproduced"])
        self.record["findings"] = []
        retried = self.replay("retro", expected=1)
        self.assertEqual(retried["escalations"], [])
        self.assertEqual(retried["roots"][0]["origin"], self.base)

    def test_invalid_review_batch_does_not_commit_the_range_or_drop_valid_incidents(self):
        head = self.commit({"README.md": "Updated tutorial.\n"})
        self.policy["budget"] = budget("retro")
        event = dict(root="bad-import", origin=self.base, revision=head, category="data",
                     date="2026-12-30", owner="maintainer", receipt_sha256=sha("first"))
        self.record = dict(runs=[], base=self.base, head=head, covered=[head], findings=[event])
        # A missing batch, JSON null and empty maps/strings cannot stand in
        # for a reviewed empty list. Replays must not duplicate the incident.
        for i, record in enumerate((self.record, *(dict(self.record, proposals=v) for v in (None, {}, "")))):
            with self.subTest(proposals=record.get("proposals", "missing")):
                report = self.replay("retro", expected=1, record=record)
                self.assertEqual(report["cursor"], self.base)
                self.assertIn("rule-review", report["problems"])
                self.assertEqual(report["escalations"], ["bad-import"] if i == 0 else [])
                self.assertEqual(report["roots"][0]["count"], 1)
        self.record.update(proposals=[], findings=[])
        clean = self.replay("retro", expected=1)
        self.assertEqual(clean["problems"], ["manual-resume"])
        self.assertEqual(clean["roots"][0]["root"], "bad-import")

    def test_retrospective_picks_up_from_last_complete_range_even_after_an_interruption(self):
        bad = self.commit({"docs/GOVERNANCE.md": "This is a sensitive policy.\n"})
        good = self.commit({"crates/iris-core/src/player.rs": "fn value() -> bool { true }\n"})
        self.policy["budget"] = budget("retro")
        self.policy["grants"].extend([grant("owner-a", "retro", "resume"), grant("reviewer", "rules", "review")])
        def finding(sha_id, category, day):
            return dict(root="focus-loss", origin=self.base, revision=sha_id, category=category,
                        date=day, owner="maintainer", receipt_sha256=sha(category))
        self.record = dict(runs=[], base=self.base, head=good, covered=[bad],
                           findings=[finding(bad, "permission", "2026-12-30")], proposals=[])
        interrupted = self.replay("retro", expected=1)
        self.assertEqual(interrupted["cursor"], self.base)
        self.assertTrue(interrupted["roots"][0]["escalate"])
        self.record["covered"].append(good)
        self.record["findings"].append(finding(good, "rollback", "2026-12-31"))
        self.record["proposals"] = [dict(root="focus-loss", author="writer", reviewer="reviewer",
                                         bad=bad, good=good, reason="rules-or-evidence", review_sha256=sha("review"))]
        checked = self.replay("retro", expected=1)
        self.assertEqual(checked["roots"][0]["count"], 2)
        self.assertEqual(checked["roots"][0]["origin"], self.base)
        self.assertTrue(checked["proposals"][0]["reproduced"])
        self.policy["resume"] = dict(actor="owner-a", checkpoint_sha256=checked["checkpoint_sha256"],
                                     replay_sha256=sha("no-write-replay"))
        done = self.replay("retro")
        self.assertEqual(done["cursor"], good)
        self.assertFalse(done["rules_changed"])
        self.record["proposals"][0]["reviewer"] = "writer"
        self.replay("retro", expected=1)
        self.assertEqual(self.git("status", "--porcelain"), "")


if __name__ == "__main__":
    unittest.main()
