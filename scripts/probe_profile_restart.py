"""Run the real desktop profile writer in successive isolated processes.

No window, account, installed profile or existing media is needed. The UIA
companion uses the same initialization and import commands with real windows.
"""
import argparse
import hashlib
import os
from pathlib import Path
import secrets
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
    for path in root.rglob("*"):
        require(not path.is_symlink(), "unexpected link in temporary profile")
        stat = path.stat()
        digest = hashlib.sha256(path.read_bytes()).digest() if path.is_file() and stat.st_size else None
        before[path.relative_to(root)] = (stat.st_ino, stat.st_mtime_ns, digest)
    return before


def new_path(root):
    return root / ("iris-next-restart-" + secrets.token_hex(16))


class Restart:
    def __init__(self, binary, root, env):
        self.binary = binary
        self.root = root
        self.env = env
        self.path = new_path(root)

    def run(self, *args, rejected=False, binary=None):
        result = subprocess.run([binary or self.binary, *args], env=self.env, cwd=self.root,
                                capture_output=True, stdin=subprocess.DEVNULL, timeout=15)
        stage = args[2] if args[0] == "--probe-profile" else args[0]
        if rejected:
            require(result.returncode == 1 and not result.stdout, f"expected rejection during {stage}")
            require(b"iris-next-dev:" in result.stderr, "missing profile rejection")
            return result.stderr
        require(result.returncode == 0, f"profile command {stage} failed with exit {result.returncode}")
        return result.stdout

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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, type=Path, help="desktop built with devtools")
    parser.add_argument("--ordinary-bin", type=Path, help="also reject development flags in this ordinary build")
    parser.add_argument("--mpv-lib-dir", type=Path, help="explicit Linux development library directory")
    args = parser.parse_args()
    binary = args.bin.resolve(strict=True)
    ordinary = args.ordinary_bin.resolve(strict=True) if args.ordinary_bin else None
    with tempfile.TemporaryDirectory(prefix="iris-restart-") as tmp:
        root = Path(tmp).resolve(strict=True)
        env = environment("windows" if os.name == "nt" else "profile", root, os.environ)
        if sys.platform.startswith("linux"):
            env = linux_player_environment(binary, env, args.mpv_lib_dir)
        Restart(binary, root, env).verify(ordinary)
    print("profile-restart: isolated import, lock contention, reopen, preferences and preservation passed")


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
        reason = error if isinstance(error, RuntimeError) else type(error).__name__
        print(f"profile-restart failed: {reason}", file=sys.stderr)
        sys.exit(1)
