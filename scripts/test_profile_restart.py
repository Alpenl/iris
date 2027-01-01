"""Offline counterexamples for the restart harness. No player or installed profile."""
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import probe_profile_restart as probe
else:
    import probe_profile_restart as probe


class RestartTests(unittest.TestCase):
    def test_note_window_requires_one_in_range_receipt_from_the_correct_stage(self):
        returned = b"iris-probe: note time 1200 ms returned to column\n"
        restored = b"iris-probe: restored note time 1200 ms\n"
        self.assertEqual(probe.note_time(returned, False), 1200)
        self.assertEqual(probe.note_time(restored, True), 1200)
        for invalid in (b"", returned, restored * 2, restored.replace(b"1200", b"0"),
                        restored.replace(b"1200", b"10000"), restored + returned):
            with self.assertRaises(RuntimeError):
                probe.note_time(invalid, True)

    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        inherited = dict(os.environ, IRIS_SETTINGS="legacy", IRIS_DATA_DIR="old", IRIS_TEST_VAULT="vault")
        self.env = probe.environment("windows" if os.name == "nt" else "profile", self.root, inherited)

    def test_reports_have_strict_fields_types_and_bounds(self):
        report = dict(revision=1, library=1, progress=0, layout=False, resume=True,
                      simultaneous=False, seek_step=7.5)
        line = json.dumps(report).encode()
        self.assertEqual(probe.read_report(line + b"\n"), report)
        invalid = [b"", b"[]", line + b"\n\n", line + b"\n" + line, line + b" " * 1025,
                   line.replace(b"{", b'{"revision":1,'), line.replace(b"7.5", b"NaN"),
                   line.replace(b"7.5", b"1e9999"), json.dumps(dict(report, secret="private")).encode()]
        for key in report:
            invalid.append(json.dumps({k: v for k, v in report.items() if k != key}).encode())
        for key, values in {
            "revision": [True, -1, 1.0], "library": [False, -1], "progress": [None, -2],
            "layout": [0], "resume": ["true"], "simultaneous": [1], "seek_step": [True, 0, 61]
        }.items():
            invalid.extend(json.dumps(dict(report, **{key: value})).encode() for value in values)
        for index, bad in enumerate(invalid):
            with self.subTest(index=index), self.assertRaises((ValueError, RuntimeError)):
                probe.read_report(bad)

    def test_snapshot_checks_bytes_at_equal_length_and_mtime_and_rejects_aliases(self):
        folder = self.root / "profile"
        folder.mkdir()
        path = folder / "settings.toml"
        path.write_bytes(b"same")
        info = path.stat()
        before = probe.snapshot(folder)
        path.write_bytes(b"size")
        os.utime(path, ns=(info.st_atime_ns, info.st_mtime_ns))
        self.assertNotEqual(before, probe.snapshot(folder))
        alias = self.root / "alias"
        os.link(path, alias)
        with self.assertRaises(RuntimeError):
            probe.snapshot(folder)
        alias.unlink()
        if os.name != "nt":
            alias.symlink_to(folder, target_is_directory=True)
            with self.assertRaises(RuntimeError):
                probe.snapshot(alias)
            (folder / "cycle").symlink_to(folder, target_is_directory=True)
            with self.assertRaises(RuntimeError):
                probe.snapshot(folder)

    def test_real_os_writer_lock_is_exclusive_until_release(self):
        lock = self.root / "profile.lock"
        lock.touch()
        command = [
            sys.executable, "-I", "-B", "-c",
            "import sys\nfrom pathlib import Path\n"
            "sys.path.insert(0, sys.argv[1])\n"
            "from probe_profile_restart import writer_lock\n"
            "try:\n    with writer_lock(Path(sys.argv[2])): pass\n"
            "except OSError: sys.exit(42)\n",
            str(Path(probe.__file__).resolve().parent), str(lock),
        ]

        def attempt():
            return subprocess.run(command, cwd=self.root, env=self.env, capture_output=True,
                                  stdin=subprocess.DEVNULL, timeout=10).returncode

        self.assertEqual(attempt(), 0)
        with probe.writer_lock(lock):
            self.assertEqual(attempt(), 42)
        self.assertEqual(attempt(), 0)
        self.assertEqual(lock.read_bytes(), b"")

    def test_runner_requires_real_rejection_and_does_not_echo_paths(self):
        runner = probe.Player(self.root / "ordinary", self.root, self.env)
        denied = b"iris-next-dev: selected profile already in use\n"
        for result in [(0, b"", denied), (1, b"output", denied), (1, b"", b"unrelated"),
                       (2, b"", denied), (1, b"", denied + os.fsencode(self.root))]:
            response = subprocess.CompletedProcess([], *result)
            with self.subTest(status=result[0]), patch.object(
                    subprocess, "run", return_value=response), self.assertRaises(RuntimeError):
                runner.run("--portable", "--verify-profile", rejected=True)
        with patch.object(subprocess, "run", return_value=subprocess.CompletedProcess(
                [], 1, b"", denied)) as run:
            self.assertEqual(runner.run("--profile-dir", self.root, "--verify-profile", rejected=True), denied)
        options = run.call_args.kwargs
        self.assertEqual(options["cwd"], self.root)
        self.assertEqual(options["stdin"], subprocess.DEVNULL)
        for key in ("HOME", "TMPDIR", "TMP", "TEMP", "USERPROFILE", "LOCALAPPDATA",
                    "APPDATA", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"):
            self.assertEqual(Path(options["env"][key]), self.root)
        self.assertFalse(any(name.startswith("IRIS_") for name in options["env"]))

    @staticmethod
    def create_reader_sample(profile):
        profile.mkdir(mode=0o700)
        lock = profile / "profile.lock"
        lock.touch()
        (profile / "library.writer").touch()
        marker = profile / "profile.id"
        marker.write_bytes(b"iris-next-v1\n12\n")
        # This is a reader test only. The player always creates its own full schema.
        db = sqlite3.connect(profile / "library.sqlite3")
        try:
            db.executescript("""
                PRAGMA application_id=0x49524953;
                CREATE TABLE state(slot INTEGER, profile INTEGER, revision INTEGER);
                INSERT INTO state VALUES (1,12,0);
                CREATE TABLE records(key TEXT);
                CREATE TABLE changes(key TEXT);
            """)
        finally:
            db.close()

    def test_independent_database_check_requires_the_same_identity_and_complete_files(self):
        profile = self.root / "iris-next"
        self.create_reader_sample(profile)
        marker = profile / "profile.id"
        lock = profile / "profile.lock"
        before = probe.snapshot(profile)
        self.assertEqual(probe.check_initialized(profile), marker.read_bytes())
        self.assertEqual(probe.snapshot(profile), before)
        for bad in (b"13", b"012", b"0", b"-1", b"+12", b"12\n", b"9223372036854775808"):
            marker.write_bytes(b"iris-next-v1\n" + bad + b"\n")
            with self.subTest(bad=bad), self.assertRaises(RuntimeError):
                probe.check_initialized(profile)
        marker.write_bytes(b"iris-next-v1\n12\n")
        lock.unlink()
        with self.assertRaises(RuntimeError):
            probe.check_initialized(profile)
        lock.mkdir()
        with self.assertRaises(RuntimeError):
            probe.check_initialized(profile)

    def test_portable_trial_never_uses_the_source_binary_or_a_hardlink(self):
        original = self.root / "installed" / "iris"
        original.parent.mkdir()
        original.write_bytes(b"original")
        program = self.root / "program"
        program.mkdir()
        alias = program / "iris"
        os.link(original, alias)
        with patch.object(subprocess, "run") as launch:
            for invalid in (original, alias):
                with self.subTest(path=invalid.name), self.assertRaises(RuntimeError):
                    probe.Ordinary(invalid, self.root, self.env).verify(portable=True)
            launch.assert_not_called()
        self.assertEqual(list(original.parent.iterdir()), [original])
        self.assertEqual(list(program.iterdir()), [alias])

    def test_false_initialization_or_verification_success_cannot_pass(self):
        for false_success, expected in [
            ("init", "missing profile initialization"),
            ("verify", "missing verification"),
            ("mutate", "verification changed user data"),
            ("experimental", "ordinary binary accepted a development option"),
            ("lock", "writer failed for another reason"),
        ]:
            root = self.root / false_success
            root.mkdir()
            runner = probe.Ordinary(root / "binary", root, self.env)
            profile = root / "Next 独立资料" / "iris-next"

            def output(*args, rejected=False):
                if rejected:
                    if false_success != "experimental" and args[0] in ("--probe-profile", "--dev-profile"):
                        return b"iris-next-dev: usage: iris "
                    return b"iris-next-dev: unrelated rejection"
                if args[-1] == "--init-profile":
                    self.create_reader_sample(profile)
                    return b"wrong" if false_success == "init" else b"iris-next: profile initialized\n"
                self.assertEqual(args[-1], "--verify-profile")
                if false_success == "mutate":
                    (profile / "unexpected").touch()
                return b"wrong" if false_success == "verify" else b"iris-next: profile verified\n"

            with self.subTest(false_success=false_success), patch.object(
                runner, "run", side_effect=output
            ), self.assertRaisesRegex(RuntimeError, expected):
                runner.verify()


if __name__ == "__main__":
    unittest.main()
