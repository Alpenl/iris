"""Run the real desktop profile writer in successive isolated processes.

Only --notes-window needs a visible desktop. No account, installed profile or existing media is needed. Use
--ordinary-bin alone for the user-facing profile commands. The optional
portable check runs only a private copy beside its own new profile.
"""
import argparse
from contextlib import contextmanager
import hashlib
import os
from pathlib import Path
import re
import secrets
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import threading

if __package__:
    from .probe_native_window import environment, linux_player_environment, write_clip
    from .run_evidence import parse_evidence_json
else:
    from probe_native_window import environment, linux_player_environment, write_clip
    from run_evidence import parse_evidence_json


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def read_report(data):
    fields = {"revision", "library", "progress", "layout", "resume", "seek_step", "simultaneous"}
    require(len(data) <= 1024 and len(data.splitlines()) == 1, "expected one bounded report")
    report = parse_evidence_json(data)
    require(isinstance(report, dict) and report.keys() == fields, "unexpected report fields")
    for key in ("revision", "library", "progress"):
        require(type(report[key]) is int and report[key] >= 0, "invalid profile count")
    for key in ("layout", "resume", "simultaneous"):
        require(type(report[key]) is bool, "invalid profile policy")
    step = report["seek_step"]
    require(type(step) in (int, float) and 1 <= step <= 60, "invalid seek step")
    return report


def snapshot(root):
    before = {}
    pending = [root]
    while pending:
        path = pending.pop()
        info = path.lstat()
        require(not stat.S_ISLNK(info.st_mode)
                and not getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT,
                "unexpected link in temporary profile")
        digest = None
        if stat.S_ISDIR(info.st_mode):
            pending.extend(path.iterdir())
        else:
            require(path != root and stat.S_ISREG(info.st_mode) and info.st_nlink == 1,
                    "unexpected file in temporary profile")
            if info.st_size:
                with path.open("rb") as stream:
                    digest = hashlib.file_digest(stream, "sha256").digest()
        before[path.relative_to(root)] = (info.st_mode, info.st_ino, info.st_mtime_ns, digest)
    return before


def new_path(root):
    return root / ("iris-next-restart-" + secrets.token_hex(16))


class Player:
    def __init__(self, binary, root, env):
        self.binary = binary
        self.root = root
        self.env = env

    def run(self, *args, rejected=False, binary=None):
        result = subprocess.run([binary or self.binary, *args], env=self.env, cwd=self.root,
                                capture_output=True, stdin=subprocess.DEVNULL, timeout=15)
        stage = args[2] if args[0] == "--probe-profile" and len(args) > 2 else args[0]
        require(os.fsencode(self.root) not in result.stdout + result.stderr, "profile path leaked")
        if rejected:
            require(result.returncode == 1 and not result.stdout, f"expected rejection during {stage}")
            require(b"iris-next-dev:" in result.stderr, "missing profile rejection")
            return result.stderr
        require(result.returncode == 0, f"profile command {stage} failed with exit {result.returncode}")
        require(b"iris-next-dev:" not in result.stderr, "unexpected startup diagnostic")
        return result.stdout


class Restart(Player):
    def __init__(self, binary, root, env):
        super().__init__(binary, root, env)
        self.path = new_path(root)

    def probe(self, action, *args):
        return read_report(self.run("--probe-profile", self.path, action, *args))

    def inspect(self):
        before = snapshot(self.path)
        report = self.probe("inspect")
        require(before == snapshot(self.path), "inspection modified a profile")
        return report

    def simultaneous(self, expected):
        # The first process flushes its report only after taking the actual
        # writer lease. EOF on the private pipe always releases that lease.
        with subprocess.Popen([self.binary, "--probe-profile", self.path, "hold"],
                              env=self.env, cwd=self.root, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as holder:
            watchdog = threading.Timer(45, holder.kill)
            watchdog.start()
            try:
                require(read_report(holder.stdout.readline(1025)) == expected, "owner read stale state")
                before = snapshot(self.path)
                denied = self.run("--probe-profile", self.path, "configure", rejected=True)
                require(b"temporary profile already in use" in denied, "second writer failed for another reason")
                require(holder.poll() is None and before == snapshot(self.path),
                        "another process modified the active profile")
                extra, _ = holder.communicate(b"x", timeout=10)
                require(not extra and holder.returncode == 0, "writer did not drain and close")
            finally:
                if holder.poll() is None:
                    holder.kill()
                    holder.wait(timeout=10)
                watchdog.cancel()
                watchdog.join(timeout=1)
        require(self.inspect() == expected, "cannot reopen after releasing the writer")

    def invalid_starts(self, ordinary):
        before = snapshot(self.path)
        for flag in ("--check-startup", "--safe-mode", "--private-window", "--probe-video"):
            self.run("--dev-profile", self.path, flag, "clip.y4m", rejected=True)
        self.run("--probe-profile", self.path, "init", rejected=True)
        for binary in (self.binary, ordinary):
            if binary:
                for flag in ("--init-profile", "--verify-profile"):
                    self.run("--profile-dir", self.path, flag, rejected=True, binary=binary)
        self.run("--probe-profile", self.path, "init", "extra", rejected=True)
        self.run("--probe-profile", self.root, "inspect", rejected=True)
        unknown = new_path(self.root)
        self.run("--probe-profile", unknown, "configure", rejected=True)
        require(not unknown.exists(), "implicitly created a profile")
        unknown.mkdir()
        self.run("--probe-profile", unknown, "init", rejected=True)
        self.run("--probe-profile", unknown, "inspect", rejected=True)
        require(not any(unknown.iterdir()), "adopted an unmarked directory")
        if ordinary:
            for command in [("--probe-profile", self.path, "inspect"),
                            ("--dev-profile", self.path, "--check-startup")]:
                diagnostic = self.run(*command, rejected=True, binary=ordinary)
                require(b"usage: iris " in diagnostic, "ordinary build parsed an experimental flag")
        self.run("--check-startup", "--private-window")
        self.run("--check-startup", "--safe-mode")
        self.run("--check-startup")
        require(before == snapshot(self.path), "startup mode touched the fixture")

    def preservation(self):
        # Only files the probe created are damaged. A failed restart must
        # not silently create new settings, migrate, or touch the old marker.
        def rejected():
            before = snapshot(self.path)
            self.run("--probe-profile", self.path, "inspect", rejected=True)
            self.run("--probe-profile", self.path, "configure", rejected=True)
            require(before == snapshot(self.path), "failed restart modified the fixture")

        profile = self.path / "iris-next"
        marker = self.path / "restart.fixture"
        lines = marker.read_bytes().splitlines(keepends=True)
        require(len(lines) == 4, "unexpected fixture marker")
        older = b"".join([lines[0], b"different-version\n", *lines[2:]])
        foreign = b"".join([*lines[:3], b"2\n" if lines[-1] == b"1\n" else b"1\n"])
        marker.write_bytes(foreign)
        rejected()
        marker.write_bytes(b"".join(lines))
        for file, bad in [
            (profile / "settings.toml", b"[broken"),
            (profile / "library.sqlite3", b"bad database"),
            (marker, older),
        ]:
            saved = file.with_suffix(".original")
            file.rename(saved)
            rejected_missing = file.name != "settings.toml"
            if rejected_missing:
                rejected()
            file.write_bytes(bad)
            rejected()
            file.rename(file.with_suffix(".damaged"))
            saved.rename(file)
        (self.path / ".iris-instance.lock").touch(exist_ok=False)
        rejected()

    def verify(self, ordinary):
        initial = self.probe("init")
        require(initial == dict(revision=0, progress=0, library=0, layout=False,
                                resume=True, seek_step=5, simultaneous=True), "unexpected initial state")
        self.invalid_starts(ordinary)
        folder = self.root / "media"
        folder.mkdir()
        write_clip(folder / "clip.y4m")
        self.run("--probe-profile", self.path, "import", self.root, rejected=True)
        require(self.inspect() == initial, "rejected import changed the library")
        imported = self.probe("import", folder)
        require(imported["revision"] > 0 and imported["library"] > 0 and not imported["progress"],
                "the synthetic clip was not indexed")
        require(self.inspect() == imported, "indexed media did not survive a restart")
        self.simultaneous(imported)
        configured = self.probe("configure")
        expected = dict(imported, resume=False, seek_step=7.5, simultaneous=False)
        require(configured == expected and self.inspect() == expected,
                "the next process did not load the saved preferences")
        self.preservation()
        require(not list(self.root.glob("iris-next-dev-*")), "temporary startup directory leaked")


@contextmanager
def writer_lock(path):
    """Use a second OS process's real lock, without a player control switch."""
    with path.open("r+b") as lock:
        if os.name == "nt":
            import msvcrt
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def check_initialized(profile):
    files = snapshot(profile)
    required = {Path(name) for name in ("profile.id", "profile.lock", "library.sqlite3", "library.writer")}
    require(files.keys() == {Path("."), *required}
            and all(stat.S_ISREG(files[path][0]) for path in required), "incomplete new profile")
    if os.name != "nt":
        require(stat.S_IMODE(profile.stat().st_mode) == 0o700, "non-private profile")
    with (profile / "profile.id").open("rb") as marker:
        identity = marker.read(65)
    lines = identity.splitlines()
    require(len(lines) == 2 and lines[0] == b"iris-next-v1" and lines[1].isdigit()
            and len(lines[1]) <= 19 and 1 <= int(lines[1]) < 2**63
            and identity == b"iris-next-v1\n%d\n" % int(lines[1]), "invalid profile identity")
    # An independent reader must see the same profile in the actual database.
    # Immutable mode never creates a sidecar or attempts rollback recovery.
    source = (profile / "library.sqlite3").as_uri() + "?mode=ro&immutable=1"
    db = sqlite3.connect(source, uri=True)
    try:
        db.execute("PRAGMA trusted_schema=OFF")
        require(db.execute("PRAGMA application_id").fetchone() == (int.from_bytes(b"IRIS", "big"),)
                and db.execute("SELECT slot,profile,revision FROM state").fetchmany(2)
                == [(1, int(lines[1]), 0)]
                and not db.execute("SELECT 1 FROM records LIMIT 1").fetchone()
                and not db.execute("SELECT 1 FROM changes LIMIT 1").fetchone(),
                "unexpected initial database state")
    finally:
        db.close()
    return identity


class Ordinary(Player):
    def verify(self, *, portable=False):
        if portable:
            # --portable derives its location from the executable, never cwd.
            # An installed binary and its neighbours are not test fixtures.
            parent = self.root / "program"
            require(self.binary.resolve(strict=True).parent == parent
                    and not parent.is_symlink() and self.binary.stat().st_nlink == 1,
                    "portable probe requires a separate program copy")
            selector = ("--portable",)
            profile = parent / "iris-next-portable"
        else:
            parent = self.root / "Next 独立资料"
            parent.mkdir(mode=0o700)
            selector = ("--profile-dir", parent)
            profile = parent / "iris-next"
        old = parent / "portable_data"
        old.mkdir()
        (old / "settings.conf").write_bytes(b"legacy")
        untouched = snapshot(old)
        if not portable:
            unknown = self.root / "unmarked"
            existing = unknown / "iris-next"
            existing.mkdir(mode=0o700, parents=True)
            (existing / "settings.toml").write_bytes(b"keep")
            reserved = new_path(self.root)
            reserved.mkdir(mode=0o700)
            for folder in (old, unknown, reserved):
                before = snapshot(folder)
                for operation in ("--init-profile", "--verify-profile"):
                    self.run("--profile-dir", folder, operation, rejected=True)
                require(before == snapshot(folder), "adopted an unrelated directory")
        self.run(*selector, "--verify-profile", rejected=True)
        require(not profile.exists(), "verification created a missing profile")
        initialized = self.run(*selector, "--init-profile")
        require(initialized == b"iris-next: profile initialized\n", "missing profile initialization")
        identity = check_initialized(profile)

        def verify(*, rejected=False, busy=False):
            before = snapshot(profile)
            result = self.run(*selector, "--verify-profile", rejected=rejected)
            if not rejected:
                require(result == b"iris-next: profile verified\n", "missing verification")
            if busy:
                require(b"selected profile already in use" in result, "writer failed for another reason")
            require(snapshot(profile) == before, "verification changed user data")

        verify()
        before = snapshot(profile)
        self.run(*selector, "--init-profile", rejected=True)
        for mode in ("--check-startup", "--safe-mode", "--private-window", "--probe-video",
                     "--portable", "--dev-profile", "--probe-profile"):
            self.run(*selector, mode, "--verify-profile", rejected=True)
            self.run(mode, *selector, "--verify-profile", rejected=True)
        for args in (("--probe-profile", profile, "inspect"), ("--dev-profile", profile)):
            denial = self.run(*args, rejected=True)
            require(b"usage: iris " in denial, "ordinary binary accepted a development option")
        for lock in ("profile.lock", "library.writer"):
            with writer_lock(profile / lock):
                verify(rejected=True, busy=True)
            verify()
        self.run("--check-startup")
        self.run("--safe-mode", "--check-startup")
        require(snapshot(profile) == before, "unselected or disallowed startup changed user data")
        if os.name != "nt":
            profile.chmod(0o500)
            try:
                verify(rejected=True)
            finally:
                profile.chmod(0o700)
            verify()

        # All mutations below target files created in this test's private root.
        # Replace a valid preference with a broken one to require actual parsing.
        settings = profile / "settings.toml"
        with settings.open("xb") as file:
            file.write(b"seek_step = 7.5\nresume_playback = false\n[unknown]\nkeep = 1\n")
        verify()
        foreign = b"iris-next-v1\n1\n" if identity != b"iris-next-v1\n1\n" else b"iris-next-v1\n2\n"
        for name, bad in (("profile.id", foreign), ("profile.lock", None), ("library.writer", None),
                          ("library.sqlite3", b"bad database"), ("settings.toml", b"[broken")):
            original = profile / name
            saved = self.root / "original"
            original.rename(saved)
            if name != "settings.toml":
                verify(rejected=True)
            if bad is not None:
                with original.open("xb") as file:
                    file.write(bad)
                verify(rejected=True)
                original.unlink()
            saved.rename(original)
            verify()
        database = profile / "library.sqlite3"
        saved = self.root / "known.sqlite3"
        database.rename(saved)
        shutil.copyfile(saved, database)
        newer = sqlite3.connect(database)
        try:
            newer.execute("PRAGMA user_version=2147483647")
            newer.commit()
        finally:
            newer.close()
        verify(rejected=True)
        database.unlink()
        saved.rename(database)
        for marker in (parent / ".iris-instance.lock", parent / "restart.fixture",
                       profile / "library.sqlite3-wal", profile / "window-layout.json"):
            with marker.open("xb") as file:
                file.write(b"invalid")
            verify(rejected=True)
            require(marker.read_bytes() == b"invalid", "failed open changed an existing file")
            marker.unlink()
        verify()
        require(snapshot(old) == untouched, "old portable directory changed")
        require(not (parent / ("iris-next" if portable else "iris-next-portable")).exists(),
                "unexpected fallback to another profile")
        require(not list(self.root.glob("iris-next-dev-*")), "temporary startup directory leaked")
        return identity


def verify_ordinary(binary, root, env, *, portable_copy=False):
    identity = Ordinary(binary, root, env).verify()
    if portable_copy:
        program = root / "program"
        program.mkdir(mode=0o700)
        copy = program / ("iris.exe" if os.name == "nt" else "iris")
        shutil.copyfile(binary, copy)
        copy.chmod(0o700)
        if os.name == "nt":
            env = dict(env, PATH=str(binary.parent) + os.pathsep + env.get("PATH", ""))
        second = Ordinary(copy, root, env).verify(portable=True)
        require(identity != second, "portable and independent profiles share an identity")


def note_time(output, restart):
    rows = [line for line in output.splitlines() if line.startswith(b"iris-probe:")]
    pattern = (rb"iris-probe: restored note time ([0-9]+) ms" if restart else
               rb"iris-probe: note time ([0-9]+) ms returned to column")
    match = re.fullmatch(pattern, rows[0]) if len(rows) == 1 else None
    require(match and 1000 <= int(match[1]) < 10000, "missing or invalid note time")
    return int(match[1])


def verify_notes(binary, root, env):
    fixture = Restart(binary, root, env)
    fixture.probe("init")
    media = root / "media"
    media.mkdir()
    clip = media / "clip.y4m"
    write_clip(clip)
    times = []
    for panel in ("note-roundtrip", "note-restart"):
        image = root / f"{panel}.png"
        child = dict(env, IRIS_DEV_SNAPSHOT=str(image), IRIS_DEV_SNAPSHOT_PANEL=panel)
        result = subprocess.run([binary, "--dev-profile", fixture.path, "--", clip],
                                cwd=root, env=child, capture_output=True, timeout=50)
        require(not result.returncode and b"iris-snapshot: err" not in result.stderr
                and b"iris-next-dev:" not in result.stderr and image.is_file()
                and image.stat().st_size > 0, f"{panel} window failed")
        times.append(note_time(result.stdout, panel == "note-restart"))
    require(times[0] == times[1], "note time changed across restart")
    print(f"profile-restart: note at {times[0]} ms survived pop-out, docking and restart")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, help="desktop built with devtools")
    parser.add_argument("--ordinary-bin", type=Path, help="ordinary desktop for persistent profile tests")
    parser.add_argument("--portable-copy", action="store_true",
                        help="copy the ordinary binary to a temporary directory to test --portable")
    parser.add_argument("--mpv-lib-dir", type=Path, help="explicit Linux development library directory")
    parser.add_argument("--notes-window", action="store_true", help="also check notes with a visible macOS desktop and --bin")
    args = parser.parse_args()
    if not (args.bin or args.ordinary_bin):
        parser.error("provide --bin or --ordinary-bin")
    if args.portable_copy and not args.ordinary_bin:
        parser.error("--portable-copy requires --ordinary-bin")
    if args.notes_window and (not args.bin or sys.platform != "darwin"):
        parser.error("--notes-window requires macOS and --bin")
    binary = args.bin.resolve(strict=True) if args.bin else None
    ordinary = args.ordinary_bin.resolve(strict=True) if args.ordinary_bin else None
    with tempfile.TemporaryDirectory(prefix="iris-restart-") as tmp:
        root = Path(tmp).resolve(strict=True)
        env = environment("windows" if os.name == "nt" else "profile", root, os.environ)
        def player_env(executable):
            if sys.platform.startswith("linux"):
                return linux_player_environment(executable, env, args.mpv_lib_dir)
            return env
        if ordinary:
            verify_ordinary(ordinary, root, player_env(ordinary), portable_copy=args.portable_copy)
        if binary:
            Restart(binary, root, player_env(binary)).verify(ordinary)
    if args.notes_window:
        with tempfile.TemporaryDirectory(prefix="iris-notes-") as tmp:
            root = Path(tmp).resolve(strict=True)
            verify_notes(binary, root, environment("profile", root, os.environ))
    if ordinary:
        print("profile-restart: ordinary initialization, reopen, locks and preservation passed")
    if args.portable_copy:
        print("profile-restart: isolated portable copy passed")
    if binary:
        print("profile-restart: isolated import, lock contention, reopen, preferences and preservation passed")


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, ValueError, sqlite3.Error, subprocess.SubprocessError) as error:
        reason = error if isinstance(error, RuntimeError) else type(error).__name__
        print(f"profile-restart failed: {reason}", file=sys.stderr)
        sys.exit(1)
