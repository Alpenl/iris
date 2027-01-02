"""Offline handoff counterexamples. No test creates a Git object or starts a validation."""

import contextlib
from datetime import datetime
import hashlib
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
    from . import iris_handoff as handoff
else:
    import iris_handoff as handoff


def blob(value):
    return "100644", hashlib.sha1(b"blob %d\0" % len(value) + value, usedforsecurity=False).hexdigest()


def baseline(entries):
    return b"".join(f"{mode} blob {oid}\t{path}\0".encode() for path, (mode, oid) in sorted(entries.items()))


class HandoffTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.first, self.peer = self.root / "one", self.root / "two"
        self.base = {"lib.rs": blob(b"base"), "deleted.rs": blob(b"target")}
        self.tree = handoff.tree_id(self.base, "sha1")
        self.head = "1" * 40
        self.data = {}
        for path in (self.first, self.peer):
            path.mkdir()
            (path / "lib.rs").write_bytes(b"base")
            (path / "deleted.rs").write_bytes(b"target")
            self.data[path] = (self.head, self.tree, "HEAD", dict(self.base), [])
        self.start = "2026-01-02T03:04:05Z"

    def query(self, path, *args, data=None):
        self.assertIn(path, self.data)
        if args[0] == "ls-tree":
            self.assertEqual(args[-1], self.tree)
            return baseline(self.base)
        if args[0] == "check-attr":
            return b"".join(name + b"\0eol\0lf\0" for name in data.split(b"\0")[:-1])
        self.fail(f"unexpected repository query {args[0]}")

    def command(self, *args, expected=0):
        out = io.StringIO()
        with (patch.object(handoff, "git", side_effect=self.query),
              patch.object(handoff, "metadata", side_effect=self.data.__getitem__),
              contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO())):
            rc = handoff.main(["--task", "M0-4g", "--tree", str(self.first), *map(str, args)])
        self.assertEqual(rc, expected, out.getvalue())
        self.assertNotIn(str(self.root), out.getvalue())
        if rc != 2:
            data = json.loads(out.getvalue())
            self.assertTrue(data["manual_review_required"])
            return data

    def save(self, *args, expected=0):
        file = self.root / "tested.json"
        file.write_text(json.dumps(self.command(*args, expected=expected)), encoding="utf-8")
        return file

    def test_only_explicit_roots_are_read_and_git_is_read_only(self):
        with patch.dict(os.environ, {"GIT_DIR": "/private", "GIT_INDEX_FILE": "wrong"}):
            with patch.object(subprocess, "check_output", return_value=b"ok") as run:
                self.assertEqual(handoff.git(self.first, "ls-files"), b"ok")
        args, kwargs = run.call_args
        self.assertEqual(kwargs["cwd"], self.first)
        self.assertNotIn("GIT_DIR", kwargs["env"])
        self.assertNotIn("GIT_INDEX_FILE", kwargs["env"])
        self.assertEqual(kwargs["env"]["GIT_ALLOW_PROTOCOL"], "")
        self.assertIn("--no-optional-locks", args[0])
        self.assertIn("--git-dir=.git", args[0])
        with self.assertRaises(ValueError):
            handoff.checkout(self.first, None)
        with self.assertRaises(ValueError):
            handoff.entries(b"100644 " + b"a"*40 + b" 2\tconflict.rs\0", index=True)
        self.assertEqual(handoff.tree_id({}, "sha1"), "4b825dc642cb6eb9a060e54bf8d69288fbee4904")

    def test_staging_undo_delete_and_untracked_bytes_survive_roundtrip(self):
        self.data[self.first][3]["lib.rs"] = blob(b"staged")
        (self.first / "deleted.rs").unlink()
        added = "new file.rs"
        self.data[self.first][4].append(added)
        source = self.first / added
        source.write_bytes(b"first")
        saved = self.save()
        row = json.loads(saved.read_text())["trees"][0]
        self.assertNotEqual(row["base"], row["index"])
        self.assertIn("lib.rs", row["staged"])
        self.assertEqual(set(row["working"]), {"lib.rs", "deleted.rs", added})
        self.assertIsNone(row["working"]["deleted.rs"])
        self.assertEqual(row["untracked"], [added])
        self.assertEqual(self.command("--tested", saved)["comparison"], [])
        old = source.stat()
        source.write_bytes(b"other")
        os.utime(source, ns=(old.st_atime_ns, old.st_mtime_ns))
        diff = self.command("--tested", saved, expected=1)["comparison"]
        self.assertEqual(diff, [{"tree": 1, "changed": ["source"], "paths": [added]}])

    def test_windows_compares_creation_time_across_path_and_handle(self):
        fields = dict(st_dev=1, st_ino=2, st_mode=0o100666, st_nlink=1, st_size=4,
                      st_mtime_ns=20, st_birthtime_ns=10, st_ctime_ns=10)
        path = SimpleNamespace(**fields)
        handle = SimpleNamespace(**{**fields, "st_ctime_ns": 20})
        with patch.object(handoff.sys, "platform", "win32"):
            key = handoff.source_identity(path)
            self.assertEqual(key, handoff.source_identity(handle))
            for name in fields.keys() - {"st_ctime_ns"}:
                changed = SimpleNamespace(**{**fields, name: fields[name] + 1})
                self.assertNotEqual(key, handoff.source_identity(changed), name)
            # Python 3.11 has no separate creation-time field.
            del path.st_birthtime_ns
            self.assertEqual(key, handoff.source_identity(path))
        with patch.object(handoff.sys, "platform", "linux"):
            self.assertNotEqual(handoff.source_identity(path), handoff.source_identity(handle))

    def test_changed_handle_during_read_stops_inspection(self):
        original = os.fstat
        calls = 0

        def change(fd):
            nonlocal calls
            calls += 1
            info = original(fd)
            if calls != 2:
                return info
            fields = {name: getattr(info, name) for name in
                      ("st_dev", "st_ino", "st_mode", "st_nlink", "st_size", "st_mtime_ns")}
            return SimpleNamespace(**fields, st_ctime_ns=info.st_ctime_ns + 1)

        with patch.object(handoff.os, "fstat", side_effect=change):
            self.command(expected=2)
        self.assertEqual(calls, 2)

    def test_expected_crlf_is_distinct_from_real_edits(self):
        before = {"win.ps1": blob(b"source\n")}
        after = {"win.ps1": blob(b"source\r\n")}
        with patch.object(handoff, "git", side_effect=[b"win.ps1\0eol\0crlf\0", b"source\n"] * 2):
            self.assertEqual(handoff.checkout_endings(self.first, before, after, "sha1"), ["win.ps1"])
            after["win.ps1"] = blob(b"edited\r\n")
            self.assertEqual(handoff.checkout_endings(self.first, before, after, "sha1"), [])

    def test_shared_index_is_not_a_conflict_but_overlapping_edits_are(self):
        self.assertFalse(self.command("--base", self.tree, "--tree", self.peer)["overlaps"])
        (self.first / "lib.rs").write_bytes(b"one")
        (self.peer / "lib.rs").write_bytes(b"two")
        data = self.command("--tree", self.peer, expected=1)
        self.assertEqual(data["overlaps"], [[[1, "lib.rs"], [2, "lib.rs"]]])
        for root in (self.first, self.peer):
            (root / "extra.rs").write_bytes(b"identical")
            self.data[root][4].append("extra.rs")
        self.assertEqual(len(self.command("--tree", self.peer, expected=1)["overlaps"]), 2)
        self.command("--tree", self.first, expected=2)

    def test_final_checkout_and_changed_head_need_separate_verification(self):
        saved = self.save()
        self.first = self.peer
        self.assertEqual(self.command("--tested", saved, expected=1)["comparison"][0]["changed"], ["checkout"])
        self.data[self.peer] = ("2" * 40, *self.data[self.peer][1:])
        diff = self.command("--tested", saved, expected=1)["comparison"][0]
        self.assertIn("head", diff["changed"])
        self.data[self.peer][3]["lib.rs"] = blob(b"new staged value")
        diff = self.command("--tested", saved, expected=1)["comparison"][0]
        self.assertIn("index", diff["changed"])
        self.assertIn("lib.rs", diff["paths"])

    def test_parallel_resume_rechecks_each_peer_without_discovering_other_trees(self):
        saved = self.save("--tree", self.peer)
        self.assertEqual(self.command("--tree", self.peer, "--tested", saved)["comparison"], [])
        (self.peer / "lib.rs").write_bytes(b"later")
        diff = self.command("--tree", self.peer, "--tested", saved, expected=1)["comparison"]
        self.assertEqual(diff, [{"tree": 2, "changed": ["source"], "paths": ["lib.rs"]}])
        with patch.object(handoff, "checkout", wraps=handoff.checkout) as inspect:
            omitted = self.command("--tested", saved, expected=1)["comparison"]
            inspect.assert_called_once_with(self.first, None)
        self.assertEqual(omitted, [{"tree": 2, "changed": ["removed"], "paths": []}])

    def test_validation_is_never_satisfied_by_a_pid(self):
        with patch.object(handoff, "process_start", return_value=self.start):
            saved = self.save("--pending", "media", 423, expected=1)
        with patch.object(handoff, "process_start") as observe:
            item = self.command("--tested", saved, expected=1)["outstanding"]["media"]
            observe.assert_not_called()
            self.assertEqual(item["status"], "check-result")
        for pid, observed, status in ((423, self.start, "observed"), (423, None, "unknown"),
                                      (423, "2026-01-02T03:04:06Z", "identity-mismatch"),
                                      (424, self.start, "identity-mismatch")):
            with self.subTest(pid=pid, status=status), patch.object(handoff, "process_start", return_value=observed):
                row = self.command("--tested", saved, "--pending", "media", pid, expected=1)
                self.assertEqual(row["outstanding"]["media"]["status"], status)
                self.assertEqual(row["outstanding"]["media"]["started"], self.start)
        with patch.object(subprocess, "check_output", side_effect=PermissionError):
            self.assertIsNone(handoff.process_start(423))
        (self.first / "lib.rs").write_bytes(b"different input")
        with patch.object(handoff, "process_start", return_value=self.start):
            changed = self.command("--tested", saved, "--pending", "media", 423, expected=1)
        self.assertEqual(changed["outstanding"]["media"]["status"], "identity-mismatch")
        self.assertEqual(changed["outstanding"]["media"]["input"], item["input"])

    def test_observer_only_requests_the_supplied_pid_and_no_command_line(self):
        with (patch.object(handoff.sys, "platform", "darwin"),
              patch.object(subprocess, "check_output", return_value=b"Fri Jan  2 03:04:05 2026 S+\n") as query):
            self.assertEqual(handoff.process_start(423), self.start)
            self.assertEqual(query.call_args.args[0], ["ps", "-p", "423", "-o", "lstart=", "-o", "stat="])
            query.return_value = b"Fri Jan  2 03:04:05 2026 Z\n"
            self.assertIsNone(handoff.process_start(423))
            query.return_value = b"malformed output\n"
            self.assertIsNone(handoff.process_start(423))
        with (patch.object(handoff.sys, "platform", "win32"),
              patch.object(subprocess, "check_output", return_value=b"2026-01-02T03:04:05.1234567Z\r\n") as query):
            self.assertEqual(handoff.process_start(423), "2026-01-02T03:04:05.123456+00:00")
            self.assertIn("Get-Process -Id 423 ", query.call_args.args[0][-1])
            query.return_value = b"not-a-timestamp\r\n"
            self.assertIsNone(handoff.process_start(423))

    def test_process_start_observes_real_subprocess_without_mocks(self):
        own_first = handoff.process_start(os.getpid())
        own_second = handoff.process_start(os.getpid())
        self.assertIsNotNone(own_first)
        self.assertIsNotNone(datetime.fromisoformat(own_first).tzinfo)
        self.assertEqual(own_first, own_second)

        with subprocess.Popen(
            [sys.executable, "-B", "-c", "import sys; sys.stdin.read()"],
            stdin=subprocess.PIPE,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        ) as probe:
            first = handoff.process_start(probe.pid)
            second = handoff.process_start(probe.pid)
            self.assertIsNotNone(first)
            self.assertIsNotNone(datetime.fromisoformat(first).tzinfo)
            self.assertEqual(first, second)
            probe.communicate(timeout=15)
            pid = probe.pid
        after = handoff.process_start(pid)
        self.assertNotEqual(after, first)

    def test_validation_loses_identity_when_branch_changes_at_the_same_commit(self):
        with patch.object(handoff, "process_start", return_value=self.start):
            saved = self.save("--pending", "probe", 423, expected=1)
            self.data[self.first] = (self.head, self.tree, "new-owner", dict(self.base), [])
            result = self.command("--tested", saved, "--pending", "probe", 423, expected=1)
            self.assertEqual(result["outstanding"]["probe"]["status"], "identity-mismatch")
            broken = json.loads(saved.read_text())
            broken["outstanding"]["probe"]["status"] = "passed"
            saved.write_text(json.dumps(broken))
            self.command("--tested", saved, expected=2)

    def test_stale_or_ambiguous_reports_and_linked_inputs_fail_closed(self):
        saved = self.save()
        content = saved.read_text()
        for modified in (content.replace("M0-4g", "M0-4a"), "{}", content.replace('"task":', '"task": "M0-4g", "task":')):
            saved.write_text(modified)
            self.command("--tested", saved, expected=2)
        with patch.object(handoff, "source_stamp", side_effect=[None, None, (1, 2)]):
            self.command(expected=2)
        if os.name != "nt":
            link = self.first / "link"
            link.symlink_to(self.peer, target_is_directory=True)
            self.data[self.first][4].append("link/lib.rs")
            self.command(expected=2)


if __name__ == "__main__":
    unittest.main()
