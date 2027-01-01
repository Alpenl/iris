"""Exercise offline preferences, staged input inspection and paired work export.

Use --ordinary-bin with the just-built player. No user profile, update source,
package or approval is accepted as input. This does not exercise a transfer.
"""
import argparse
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import sqlite3
import stat
import subprocess
import sys
import tempfile
import threading

if __package__:
    from . import probe_profile_maintenance as maintenance
    from .release import next_install_layout as layout
else:
    import probe_profile_maintenance as maintenance
    from release import next_install_layout as layout

restart = maintenance.restart
require = restart.require
snapshot = restart.snapshot
create = maintenance.create
LEGACY = maintenance.SETTINGS + b"auto_update=off\n"
POLICIES = ("notify", "pre-download", "disabled")
STOPPED = (b"automatic-check=stopped check-now=stopped download=stopped install=blocked "
           b"scope=current-player reason=no-next-installation-record")
ERRORS = {
    "ordinary": b"usage: iris [--check-startup] [--safe-mode | --private-window] [--] [local files or folders...]",
    "usage": (b"usage: iris --profile-dir ABSOLUTE_PARENT "
              b"(--update-status | --update-policy notify|pre-download|disabled)"),
    "missing": b"select an existing normal Next profile with --profile-dir",
    "busy": b"profile in use, close the other instance and try again",
    "damaged": b"invalid or unreadable update preference, keep the original and check the profile",
    "changed": b"profile or update preference changed, review again",
    "reply": b"profile maintenance confirmation rejected; preview again",
    "export-conflict": b"choose a separate empty local directory, then review the export again",
    "selector": b"missing, unsafe or invalid Next update record, preserve all copies",
    "assembly": b"staged files missing, changed or inconsistent with the pinned build",
}


def details(stored):
    require(stored is None or stored in POLICIES, "invalid expected preference")
    source = "default" if stored is None else "profile"
    value = "notify" if stored is None else stored
    return f"user-policy={value} policy-source={source} update-source=unavailable ".encode() + STOPPED


def preview(line, stored, selected):
    """Reject a changed target, scope or extra field before replying."""
    require(selected in POLICIES and selected != stored, "not a policy change")
    prefix = (b"iris-next: preview action=update-policy offline preference-only " + details(stored)
              + b" selected-policy=" + selected.encode() + b" confirm=")
    require(line.startswith(prefix) and re.fullmatch(rb"[0-9a-f]{64}\n", line[len(prefix):]),
            "unexpected or incomplete update preference preview")
    return line[len(prefix):-1]


def outcome(code, out, err, *, expected=None, error=None):
    require((expected is None) != (error is None), "missing or ambiguous expected outcome")
    if error is not None:
        require(code == 1 and not out and err == b"iris-next-dev: " + ERRORS[error] + b"\n",
                f"expected a sanitized {error} rejection")
    else:
        require(code == 0 and out == expected and not err, "unexpected update preference result")


def only_publication(case, before, target, content):
    """The one allowed publication can change its containing directory's time."""
    name = target.relative_to(case)
    after = snapshot(case)
    require(after.keys() == before.keys() | {name}, "unexpected files after publication")
    require(stat.S_ISREG(after[name][0]) and after[name][-1] == hashlib.sha256(content).digest(),
            "incorrect bytes after publication")
    for path, stamp in before.items():
        if path == name.parent:
            require(stamp[:2] == after[path][:2], "replaced the selected directory")
        elif path != name:
            require(stamp == after[path], "publication changed unrelated data")


def host_install():
    system, install = {"win32": ("windows", "windows-zip"), "darwin": ("macos", "macos-app"),
                       "linux": ("linux", "linux-appimage")}[sys.platform]
    arch = "arm64" if system == "macos" and platform.machine() == "arm64" else "x86_64"
    return system, arch, install


def staged_fixture(folder):
    """Use only inert files and the repository's local installation templates."""
    system, arch, install = host_install()
    item = layout.identity(f"{system}-{arch}", install, "dev")
    root = folder / "payload" / item["root"]
    player = Path(item["executable"])
    worker = player.with_name("iris-pdf-worker" + player.suffix)
    resource = Path("Contents/Resources") if system == "macos" else worker.parent
    seal = resource / "iris-pdf-worker.sha256"
    notice = Path(item["compliance"]) / "LICENSE"
    helper = b"inert helper"
    inputs = {player.as_posix(): (b"inert player", True), worker.as_posix(): (helper, True),
              seal.as_posix(): (hashlib.sha256(helper).hexdigest().encode() + b"\n", False),
              notice.as_posix(): (b"synthetic notice", False)}
    build = dict(schema=1, version="0.0.71", build=31, commit="5" * 40, identity=item,
                 files={name: layout.record(*data) for name, data in inputs.items()})
    data = layout.encode(build)
    digest = hashlib.sha256(data).hexdigest()
    additions, _ = layout.generated(build, digest, Path.read_bytes)
    for name, (body, executable) in (inputs | additions).items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        create(path, body)
        path.chmod(0o755 if executable else 0o644)
    create(folder / "next-build.json", data)
    return digest, [root / path for path in (worker, seal, notice)]


def recovery_fixture(root, *, committed):
    """Independent copy of the on-disk format. No execution, pins or network input."""
    system, arch, install = host_install()
    target = dict(app_id="io.github.alpenl.iris-next.dev", channel="dev", platform=system, arch=arch,
                  install_type=install, repository="fixture/next")
    owner = root / "installations" / install
    control = owner / "control"
    revoked = root / "security/revocations"
    # A withdrawn program and its staging tree may already be gone.
    folders = [control, revoked]
    if not committed:
        folders.extend([owner / "programs", owner / "staging"])
    for folder in folders:
        folder.mkdir(mode=0o700, parents=True)

    def encode(value):
        return json.dumps(value, separators=(",", ":")).encode()

    def checksum(value):
        return list(hashlib.sha256(encode(value)).digest())

    first = [4, [4] * 32, 10, 1, 1]
    second = [8, [8] * 32, 10, 2, 2]
    record = dict(target=target, active=second if committed else first, retained=first if committed else None,
                  pending=None if committed else {"Trial": second}, highest=[8, [6] * 32])
    create(control / "update-pair.lock")
    create(control / "update-pair.json", encode(dict(record=record, checksum=checksum(record))))
    programs = [second[1]]
    create(revoked / "programs.json", encode(programs))
    create(revoked.parent / "withdrawal-head", bytes(checksum(programs)))
    drafts = [
        {"note.md": b"before upgrade"},
        {"note.md": b"edited after commit", "new.md": b"new", "files/frame.jpg": maintenance.FRAME},
    ]
    for generation, files in enumerate(drafts, 1):
        folder = root / "profiles/p10" / f"g{generation}"
        (folder / "work").mkdir(mode=0o700, parents=True)
        create(folder / "format.txt", str(generation).encode())
        for name in ("cache", "media", "models", "grants"):
            create(folder / name, maintenance.OMITTED)
        for name, data in files.items():
            path = folder / "work" / name
            path.parent.mkdir(mode=0o700, exist_ok=True)
            create(path, data)
    selected = drafts[int(committed)]
    fields = dict(offline="true", selected=8 if committed else 4,
                  **{"data-format": 2 if committed else 1, "withdrawal-source": "local"},
                  phase="committed" if committed else "trial", withdrawn=str(committed).lower(),
                  files=len(selected), bytes=sum(map(len, selected.values())), install="blocked")
    args = ["--control", control, "--channel", "dev", "--install-type", install,
            "--repository", target["repository"]]
    return args, fields, selected


def only_work_publication(case, before, destination, expected):
    """A confirmed copy is independent of both generations and the live deny-list."""
    relative = destination.relative_to(case)
    after = snapshot(case)
    require(before[relative][:2] == after[relative][:2], "replaced recovery destination")
    unchanged = {key: value for key, value in after.items() if not key.is_relative_to(relative)}
    require(unchanged == {key: value for key, value in before.items() if not key.is_relative_to(relative)},
            "work export changed the installation or an unrelated profile")
    folder = destination / "Iris-recovered-work"
    files = {folder / name: content for name, content in expected.items()}
    directories = {folder} | {path.parent for path in files}
    require(set(destination.rglob("*")) == directories | set(files), "unexpected exported tree")
    for path, content in files.items():
        require(path.is_file() and path.read_bytes() == content, "wrong generation or damaged work")


def dialogue(player, args, stored, selected, decision, *, between=None, terminal=False, parent=None):
    """Check a fresh live preview. Deliberate races occur only in the probe's own tree."""
    before = snapshot(player.case)
    target = (parent or player.parent) / "iris-next" / "update-policy"
    with ExitStack() as stack:
        source = subprocess.PIPE
        if terminal:
            require(decision == "cancel", "the terminal check only cancels")
            master, source = os.openpty()
            stack.callback(os.close, master)
            stack.callback(os.close, source)
        child = stack.enter_context(subprocess.Popen(
            [player.binary, *args], cwd=player.root, env=player.env,
            stdin=source, stdout=subprocess.PIPE, stderr=subprocess.PIPE, bufsize=0))
        watchdog = threading.Timer(50, child.kill)
        watchdog.start()
        try:
            token = preview(child.stdout.readline(maintenance.LIMIT + 1), stored, selected)
            require(token not in player.used, "reused confirmation")
            player.used.add(token)
            if terminal:
                for expected in (
                    b"Save this local preference only. No update source is enabled. "
                    b"Nothing will be sent, downloaded or installed.\n",
                    b"Enter 'confirm " + token + b"' to save or 'cancel' to keep the current setting.\n",
                ):
                    require(child.stderr.readline(maintenance.LIMIT + 1) == expected,
                            "terminal guidance differs from the current preview")
            require(child.poll() is None and before == snapshot(player.case),
                    "preview exited or changed data before a decision")
            if between:
                between()
            prior = snapshot(player.case) if between else before
            require(child.poll() is None and (decision == "stale" or prior == before),
                    "unexpected exit or write before a decision")
            command = b"confirm " + token + b"\n"
            if decision in ("cancel", "blank", "eof"):
                command = {"cancel": b"cancel\n", "blank": b"\n", "eof": b""}[decision]
                result = dict(expected=b"iris-next: cancelled action=update-policy\n")
            elif decision == "save":
                result = dict(expected=b"iris-next: offline saved action=update-policy " + details(selected) + b"\n")
            elif decision == "stale":
                name = target.relative_to(player.case)
                require(between and prior.get(name) != before.get(name), "missing intervening preference edit")
                result = dict(error="changed")
            elif decision == "truncated":
                command = command[:-1]
                result = dict(error="reply")
            else:
                require(isinstance(decision, bytes) and decision in player.used and decision != token,
                        "expected a separate previous confirmation")
                command = b"confirm " + decision + b"\n"
                result = dict(error="reply")
            if terminal:
                require(os.write(master, command) == len(command), "terminal response incomplete")
                command = None
            out, err = child.communicate(command, timeout=15)
            outcome(child.returncode, out, err, **result)
            if decision == "save":
                only_publication(player.case, prior, target, selected.encode())
            else:
                require(prior == snapshot(player.case), "a cancelled or rejected choice modified data")
            return token
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=10)
            watchdog.cancel()
            watchdog.join(timeout=1)


class Preference(maintenance.Maintenance):
    def check(self, *args, **expected):
        before = snapshot(self.case)
        result = subprocess.run([self.binary, *args], cwd=self.root, env=self.env,
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=15)
        outcome(result.returncode, result.stdout, result.stderr, **expected)
        require(snapshot(self.case) == before, "read-only or rejected command changed data")

    def status(self, stored, *, parent=None):
        parent = parent or self.parent
        self.check("--profile-dir", parent, "--update-status",
                   expected=b"iris-next: offline read-only " + details(stored) + b"\n")
        path = parent / "iris-next" / "update-policy"
        if stored is None:
            require(not path.exists(), "implicitly saved the default policy")
        else:
            require(path.read_bytes() == stored.encode(), "reopened policy differs from disk")

    def choose(self, stored, selected, decision="save", *, parent=None, **options):
        args = ["--profile-dir", parent or self.parent, "--update-policy", selected]
        token = dialogue(self, args, stored, selected, decision, parent=parent, **options)
        if decision != "stale":
            self.status(selected if decision == "save" else stored, parent=parent)
        return token

    def import_settings(self, parent, stored):
        before = snapshot(self.case)
        preview_fields = dict(status="ready", differences=2, omitted=5,
                              source_bytes=len(LEGACY), write_bytes=len(maintenance.PREFERENCES))
        maintenance.review(self, self.args("import-preferences", parent=parent), "import-preferences",
                           preview_fields, completed=dict(outcome="imported"))
        only_publication(self.case, before, parent / "iris-next" / "settings.toml", maintenance.PREFERENCES)
        self.status(stored, parent=parent)

    def admission(self):
        self.check("--probe-profile", self.parent, "inspect", error="ordinary")
        self.check("--update-status", expected=b"iris-next: offline read-only default-policy=notify "
                   + STOPPED + b"\n")
        for args in (("--update-status",), ("--update-policy", "disabled")):
            self.check("--profile-dir", self.parent, *args, error="missing")
        for args in (("--update-policy", "auto"), ("--update-policy", "disabled", "--confirm"),
                     ("--update-status", "--private-window"), ("--update-policy", "notify", "media")):
            self.check("--profile-dir", self.parent, *args, error="usage")

    def contention(self):
        # The other ordinary player is paused on its own user confirmation.
        self.check("--profile-dir", self.parent, "--update-status", error="busy")
        self.check("--profile-dir", self.parent, "--update-policy", "notify", error="busy")

    def preservation(self):
        path = self.profile / "update-policy"

        def replace_identical():
            path.rename(self.case / "before-replacement")
            create(path, b"pre-download")

        self.choose("pre-download", "disabled", "stale", between=replace_identical)
        self.status("pre-download")
        self.choose("pre-download", "disabled")
        self.check("--profile-dir", self.parent, "--update-policy", "disabled",
                   expected=b"iris-next: offline unchanged " + details("disabled") + b"\n")
        self.choose("disabled", "notify")
        original = self.case / "before-damage"
        path.rename(original)
        for i, damaged in enumerate((b"", b"\xff", b"notify\n", b"x" * 33)):
            create(path, damaged)
            self.check("--profile-dir", self.parent, "--update-status", error="damaged")
            self.check("--profile-dir", self.parent, "--update-policy", "disabled", error="damaged")
            path.rename(self.case / f"damaged-{i}")
        original.rename(path)
        self.status("notify")

    def check_assembly(self):
        folder = self.case / "build"
        pin, inputs = staged_fixture(folder)
        args = ["--update-status", "--assembly", folder, "--build-sha256", pin]
        expected = (f"iris-next: offline read-only default-policy=notify automatic-check=stopped "
                    f"check-now=stopped download=stopped install=blocked scope=build-inputs-and-policy-match-digest "
                    f"channel=dev install-type={host_install()[2]} version=0.0.71 build=31 "
                    f"package-policy=disabled signature=unsigned reason=no-trusted-next-source\n").encode()
        self.check(*args, expected=expected)
        for file in inputs:
            original = file.read_bytes()
            file.write_bytes(b"x" * len(original))
            self.check(*args, error="assembly")
            file.write_bytes(original)
        self.check(*args, expected=expected)
        adjacent = folder / "payload" / "Iris Next Preview"
        adjacent.mkdir(mode=0o700)
        self.check(*args, error="assembly")
        adjacent.rmdir()
        create(inputs[0].with_name("unlisted-runtime"), b"extra")
        self.check(*args, error="assembly")

    def export_work(self):
        for committed in (False, True):
            root = self.case / ("after" if committed else "before")
            scope, fields, expected = recovery_fixture(root, committed=committed)
            output = self.case / ("new-copy" if committed else "old-copy")
            output.mkdir(mode=0o700)
            args = ["--export-update-work", output, *scope]
            self.check(*args[:-1], "fixture/foreign", error="selector")
            path = root / "security/revocations/programs.json"
            committed_table = path.read_bytes()
            path.write_bytes(b"[]")
            self.check(*args, error="selector")
            path.write_bytes(committed_table)
            cancelled = maintenance.review(self, args, "export-update-work", fields, decision="cancel")
            maintenance.review(self, args, "export-update-work", fields, decision=cancelled)
            before = snapshot(self.case)
            maintenance.review(self, args, "export-update-work", fields,
                               completed=dict(fields, output="Iris-recovered-work"))
            only_work_publication(self.case, before, output, expected)
            self.check(*args, error="export-conflict")

    def verify(self):
        self.admission()
        self.old.mkdir(mode=0o700)
        for lock in (".iris-instance.lock", ".iris-profile-restore.lock"):
            create(self.old / lock)
        create(self.old / "settings.conf", LEGACY)
        legacy = snapshot(self.old)
        other = self.case / "other"
        other.mkdir(mode=0o700)
        require(self.initialize(self.parent) != self.initialize(other), "profile identity reused")
        create(self.profile / "startup-attempts", b"iris-next-start-v1\n2\n")
        works = self.profile / "works"
        works.mkdir(mode=0o700)
        create(works / "draft.md", b"synthetic unsaved work")
        self.status(None)
        self.import_settings(other, None)
        token = self.choose(None, "disabled", "cancel", between=self.contention)
        self.choose(None, "disabled", token)
        for decision in ("eof", "blank", "truncated"):
            self.choose(None, "notify", decision)
        if hasattr(os, "openpty"):
            self.choose(None, "pre-download", "cancel", terminal=True)
        self.choose(None, "pre-download")
        self.import_settings(self.parent, "pre-download")
        self.preservation()
        self.reopen()

        # The second profile imported conventional settings first. No default
        # was persisted. A file created while reviewing must win the race.
        self.status(None, parent=other)
        self.choose(None, "notify", "stale", parent=other,
                    between=lambda: create(other / "iris-next" / "update-policy", b"disabled"))
        self.status("disabled", parent=other)
        self.choose("disabled", "pre-download", parent=other)
        self.status("notify")
        self.check_assembly()
        self.export_work()
        require(snapshot(self.old) == legacy, "old settings or locks changed")
        require(set(self.root.iterdir()) == {self.case}, "unexpected writes outside the selected profiles")


def digest(binary):
    with binary.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def run(binary, mpv_lib_dir=None):
    binary = binary.resolve(strict=True)
    require(binary.is_file(), "expected the ordinary player executable")
    identity = digest(binary)
    with tempfile.TemporaryDirectory(prefix="iup-") as tmp:
        root = Path(tmp).resolve(strict=True)
        env = restart.environment("windows" if os.name == "nt" else "profile", root, os.environ)
        if sys.platform.startswith("linux"):
            env = restart.linux_player_environment(binary, env, mpv_lib_dir)
        Preference(binary, root, env).verify()
    require(identity == digest(binary), "player changed during the probe")
    return identity


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--ordinary-bin", type=Path, required=True)
    parser.add_argument("--mpv-lib-dir", type=Path, help="explicit Linux development library directory")
    args = parser.parse_args()
    identity = run(args.ordinary_bin, args.mpv_lib_dir)
    prompt = "pipe+terminal" if hasattr(os, "openpty") else "pipe"
    print(f"update-preference: offline choices, cancellation, reopen, lock, corruption, replacement, "
          f"both import orders, staged inputs and paired work export passed prompt={prompt} player-sha256={identity}")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, RuntimeError, sqlite3.Error, subprocess.SubprocessError) as failure:
        reason = failure if isinstance(failure, RuntimeError) else type(failure).__name__
        print(f"update-preference failed: {reason}", file=sys.stderr)
        sys.exit(1)
