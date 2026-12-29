"""No Cargo, media processes or real checkout cleanup in project checks."""
import argparse
from contextlib import redirect_stderr, redirect_stdout
import hashlib
import io
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
import acceptance_report as report  # noqa: E402
import dev_disk as disk  # noqa: E402
import run_evidence as evidence  # noqa: E402


def write(path, data=b""):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return path


class Fixture(unittest.TestCase):
    def setUp(self):
        self.env = self.enterContext(patch.dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
                                                GITHUB_ACTIONS="false", IRIS_V2_PREBUILT_FIXTURES=""))
        for name in (*disk.TARGET_ENV, "IRIS_MIN_FREE_GIB", "GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"):
            self.env.pop(name, None)
        self.tmp = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.root = self.tmp / "checkout"
        self.target = self.root / "target"
        self.debug = self.target / "debug"
        self.parser = argparse.ArgumentParser()
        disk.register(self.parser.add_subparsers(dest="action", required=True))
        self.log = self.enterContext(redirect_stdout(io.StringIO()))
        self.enterContext(redirect_stderr(self.log))
        self.enterContext(patch.object(report, "ROOT", self.root))
        write(self.root / ".gitignore", b"/target\n/out\n")
        write(self.root / "apps/desktop/src/main.rs", b"fn main() {}")
        write(self.root / "Cargo.toml",
              b'[workspace]\nmembers=["apps/desktop"]\n[workspace.package]\nversion="0.0.1"\n')
        for path in ("docs/TESTING.md", "docs/PLUGIN_V2_ARCHITECTURE.md"):
            write(self.root / path, (SCRIPTS.parent / path).read_bytes())
        self.git("init", "-q")
        self.git("add", ".")
        self.git("-c", "user.name=test", "-c", "user.email=test@example.invalid", "commit", "-qm", "fixture")

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.root, capture_output=True, check=True)

    def command(self, *args):
        return disk.execute(self.parser.parse_args(args), self.root)


class Disk(Fixture):
    def test_space_checks_target_and_build_volumes_without_creating_directories(self):
        self.env.update(CARGO_TARGET_DIR="target", CARGO_BUILD_BUILD_DIR=str(self.tmp / "other/build"))
        usage = shutil.disk_usage(self.tmp)
        for available, fails in [(2 * disk.GIB, False), (2 * disk.GIB - 1, True)]:
            def usage_at(path):
                if not path.exists():
                    raise FileNotFoundError
                return usage._replace(free=available if path == self.tmp else 3 * disk.GIB)

            with patch.object(shutil, "disk_usage", side_effect=usage_at):
                if fails:
                    with self.assertRaisesRegex(ValueError, "GiB free"):
                        disk.check_build_space(self.root)
                else:
                    disk.check_build_space(self.root)
        self.assertFalse(self.target.exists())
        self.assertFalse((self.tmp / "other").exists())
        self.env["IRIS_MIN_FREE_GIB"] = "-1"
        with self.assertRaises(ValueError):
            disk.check_build_space(self.root)
        self.env["IRIS_MIN_FREE_GIB"] = "0"
        with patch.object(shutil, "disk_usage", side_effect=AssertionError):
            disk.check_build_space(self.root)

    def test_disk_matches_both_cargo_layouts_by_digest_and_counts_each_inode_once(self):
        second = self.tmp / "other checkout"
        self.git("worktree", "add", "--detach", str(second))
        data = b"x" * disk.MIN_BINARY
        first = write(self.debug / "deps/iris_app-0123456789abcdef", data)
        alias = self.debug / "deps/iris_app-1234567890abcdef"
        os.link(first, alias)
        current = write(second / "target/debug/build/iris-app/0123456789abcdef/out/iris_app-0123456789abcdef", data)
        different = write(self.debug / "iris", b"y" * len(data))
        release = write(self.target / "release/iris", data)
        write(second / "out/Iris.app/file", b"package")
        with patch.object(disk, "_active", return_value={disk._identity(first.stat())}):
            self.assertEqual(self.command("disk"), 0)
        output = self.log.getvalue()
        self.assertIn(hashlib.sha256(data).hexdigest(), output)
        self.assertIn("Duplicate debug/test binary", output)
        self.assertIn("in use", output)
        self.assertIn("hardlinks=2", output)
        self.assertIn("target/debug/deps=1048576", output)
        self.assertIn(current.name, output)
        self.assertNotIn(str(different) + "'", output)
        self.assertNotIn(str(release), output)
        self.assertTrue(all(file.exists() for file in (first, current, alias, different, release)))

    def test_changed_binary_path_is_never_reported_as_a_duplicate(self):
        first = write(self.debug / "iris", b"abcd")
        second = write(self.debug / "copy", b"abcd")
        inventory = {4: [(p, disk._stamp(p.lstat())) for p in (first, second)]}
        replacement = write(self.debug / "replacement", b"abcd")
        real_digest = hashlib.file_digest

        def change_during_hash(stream, algorithm):
            if stream.name == str(first):
                replacement.replace(second)
            return real_digest(stream, algorithm)

        with patch.object(hashlib, "file_digest", side_effect=change_during_hash):
            disk._duplicates(inventory)
        self.assertIn("Skipped changed", self.log.getvalue())
        self.assertNotIn("Duplicate debug", self.log.getvalue())

    def test_no_apply_abbreviation_or_mixed_flags(self):
        for flags in (["--app"], ["--dry-run", "--apply"]):
            with self.assertRaises(SystemExit):
                self.command("clean", *flags)

    def test_unknown_open_files_cannot_authorize_cleanup(self):
        self.debug.mkdir(parents=True)
        with patch.object(disk, "_active", return_value=None):
            self.assertNotEqual(self.command("clean", "--apply"), 0)


@unittest.skipUnless(os.name == "posix", "cleanup requires POSIX directory descriptors")
class Cleanup(Fixture):
    def cache(self):
        # A complete Rust 1.100 session plus its sibling lock. Leave unrelated outputs intact.
        self.active = self.enterContext(patch.object(disk, "_active", return_value=set()))
        for lock in disk.LOCKS:
            write(self.debug / lock)
        write(self.target / "CACHEDIR.TAG", b"Signature: 8a477f597d28d172789f06886806bc55\n")
        write(self.debug / "iris.d", os.fsencode(f"{self.debug}/iris: {self.root}/apps/desktop/src/main.rs\n"))
        self.binary = write(self.debug / "iris", b"tested binary")
        base = self.debug / "incremental/iris-030j9dcy7u46c"
        self.lock = write(base / "s-hp0hl2ryih-0js8e6r.lock")
        self.session = base / "s-hp0hl2ryih-0js8e6r-chresxdos6pitrohg4te6fgm3"
        product = "0k5tjohiizlz1klu81lys7bt3.o"
        self.product = write(self.session / product, b"\xcf\xfa\xed\xfeobject")
        for name in disk.TABLES:
            header = b"RSIC\x00\x00\x1e1.100.0 (0ef1bc386 2026-11-09)"
            write(self.session / name, header + (os.fsencode(product) if name == "work-products.bin" else b""))

    def receipt(self):
        path = self.target / "v2-contracts/folder-skips.json"
        observed = dict(intro=6, before_outro=10.9, after_outro=18, rewind=1.5,
                        manual_outro=11.9, nested_folder=0.7, privacy=0.7)
        fixtures = {"episode.mp4": "c" * 64, "ffmpeg": "d" * 64}
        with evidence.record_run(self.root, {"folder-skips": path}) as run:
            binary = run.watch(self.binary)
            raw = dict(observations_seconds=observed, fixtures=fixtures, executable_sha256=binary,
                       checks=["intro", "natural-eof", "rewind", "manual-outro", "nested-folder",
                               "privacy", "media-unchanged"])
            run.passed("folder-skips", raw, binary, fixtures)
        self.assertEqual(report.collect(self.target)["records"]["folder-skips"]["status"], "passed")
        return path

    def test_apply_keeps_evidence_executables_dependencies_release_and_untracked_files(self):
        self.cache()
        path = self.receipt()
        protected = [path, evidence.evidence_path(path), self.binary, self.lock,
                     write(self.target / "release/iris", b"release"),
                     write(self.debug / "build/iris/1234567890abcdef/out/iris-1234567890abcdef", b"test"),
                     write(self.debug / "incremental/not_iris-030j9dcy7u46c/notes", b"notes"),
                     write(self.debug / "deps/libsomething.rlib", b"dependency"),
                     write(self.target / "README", b"manual")]
        snapshot = {p: p.read_bytes() for p in protected}
        for args in [(), ("--dry-run",)]:
            self.assertEqual(self.command("clean", *args), 0, self.log.getvalue())
            self.assertTrue(self.product.exists())
        self.assertIn("Candidate", self.log.getvalue())
        with patch.object(report, "collect", wraps=report.collect) as collect:
            self.assertEqual(self.command("clean", "--apply"), 0, self.log.getvalue())
            self.assertEqual(collect.call_count, 2)
        self.assertFalse(self.product.exists())
        self.assertEqual({p: p.read_bytes() for p in protected}, snapshot)
        self.assertIn("Free after", self.log.getvalue())
        self.assertIn("unchanged (1 records present)", self.log.getvalue())

    def test_foreign_and_symlinked_targets_are_untouched(self):
        self.cache()
        foreign = self.tmp / "external"
        with patch.dict(os.environ, CARGO_TARGET_DIR=str(foreign)):
            self.assertNotEqual(self.command("clean", "--apply"), 0)
        self.assertTrue(self.product.exists())
        self.target.rename(foreign)
        self.target.symlink_to(foreign, target_is_directory=True)
        self.assertNotEqual(self.command("clean", "--apply"), 0)
        self.assertEqual(self.command("disk"), 0)
        self.assertIn("links=1", self.log.getvalue())
        self.assertTrue(self.product.exists())

    def test_manual_entry_nested_repo_changed_origin_and_hard_link_are_protected(self):
        self.cache()
        notes = write(self.session / "notes.txt", b"keep me")
        self.assertEqual(self.command("clean", "--apply"), 0)
        self.assertEqual(notes.read_bytes(), b"keep me")
        notes.unlink()
        nested = write(self.session / ".git", b"other worktree")
        self.assertNotEqual(self.command("clean", "--apply"), 0)
        nested.unlink()
        link = self.session / "symlink"
        link.symlink_to(self.root / "Cargo.toml")
        self.assertNotEqual(self.command("clean", "--apply"), 0)
        link.unlink()
        os.link(self.product, self.tmp / "shared")
        self.assertNotEqual(self.command("clean", "--apply"), 0)
        (self.tmp / "shared").unlink()
        write(self.debug / "iris.d", b"another checkout")
        self.assertNotEqual(self.command("clean", "--apply"), 0)
        self.assertTrue(self.product.exists())

    def test_tracked_and_invalid_evidence_block_apply(self):
        self.cache()
        path = self.receipt()
        self.binary.write_bytes(b"replaced")
        self.assertNotEqual(self.command("clean", "--apply"), 0)
        self.assertIn("invalid evidence", self.log.getvalue())
        self.assertTrue(path.exists())
        self.git("add", "-f", str(self.product))
        self.assertNotEqual(self.command("clean", "--apply"), 0)
        self.assertIn("tracked or unignored", self.log.getvalue())
        self.assertTrue(self.product.exists())

    def test_cargo_and_rustc_locks_and_new_readers_block_apply(self):
        import fcntl

        self.cache()
        for lock in [self.lock, *(self.debug / p for p in disk.LOCKS)]:
            with lock.open("r+b") as f:
                fcntl.flock(f.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                self.assertNotEqual(self.command("clean", "--apply"), 0)
        self.active.side_effect = [set(), {disk._identity(self.product.stat())}]
        self.assertNotEqual(self.command("clean", "--apply"), 0)
        self.assertTrue(self.product.exists())

    def test_cancellation_releases_locks_and_rechecks_evidence(self):
        self.cache()
        with (patch.object(disk.os, "unlink", side_effect=KeyboardInterrupt),
              patch.object(report, "collect", wraps=report.collect) as collect):
            self.assertEqual(self.command("clean", "--apply"), 130)
            self.assertEqual(collect.call_count, 2)
        self.assertTrue(self.product.exists())
        self.assertEqual(self.command("clean", "--apply"), 0)
        self.assertFalse(self.product.exists())

    def test_changed_file_after_planning_is_not_deleted(self):
        self.cache()

        def replace():
            self.product.write_bytes(b"manual replacement")
            return set()

        self.active.side_effect = lambda: set() if self.active.call_count == 1 else replace()
        self.assertNotEqual(self.command("clean", "--apply"), 0)
        self.assertEqual(self.product.read_bytes(), b"manual replacement")


if __name__ == "__main__":
    unittest.main()
