"""Exercise the ordinary desktop's maintenance commands in new private directories.

The only inputs are a player binary and an optional Linux development library.
Only the player initializes the database, publishes imports and restores files.
Synthetic old-format notes, preferences, records and queues are written by this script.
"""
import argparse
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import tomllib
from typing import NamedTuple

if __package__:
    from . import probe_profile_restart as restart
else:
    import probe_profile_restart as restart


require = restart.require
snapshot = restart.snapshot
DATABASE = "library.sqlite3"
OMITTED = b"synthetic-private-marker"
SETTINGS = (b"seek_step=2.5\nresume_playback=false\ntelemetry_enabled=true\n"
            b"privacy_mode=true\nplugin_developer_mode=true\naccount_token=" + OMITTED + b"\n")
PREFERENCES = b"resume_playback = false\nseek_step = 2.5\n"
# A single gray pixel with one-bit DC and AC codes, no metadata or external codec.
FRAME = bytes.fromhex(
    "ffd8 ffdb004300" + "01" * 64 + "ffc0000b080001000101011100"
    "ffc400260001" + "00" * 16 + "1001" + "00" * 16 + "ffda0008010100003f003fffd9"
)
FRAME_DIGEST = hashlib.sha256(FRAME).hexdigest()
MARKDOWN = (f"# 原稿\r\n> 字幕与转写\r\n[时间](#t=400)\r\n![帧](attachment:{FRAME_DIGEST})\r\n"
            f"![未找到](attachment:{'ab' * 32})\r\n").encode()
DETACHED = b"earlier revision\n"
UNMATCHED = b"[time](#t=400)\n"
UNMATCHED_KEY = b"file:///legacy/offline%20sample.mkv"
UNMATCHED_STEM = hashlib.sha256(UNMATCHED_KEY).hexdigest()
LIMIT = 1024
OPTIONS = {
    "backup": "--backup-profile",
    "backup-preferences": "--backup-preferences",
    "restore-preferences": "--restore-preferences",
    "restore": "--restore-profile",
    "repair": "--repair-profile",
    "import-preferences": "--import-preferences",
    "import-note": "--import-note",
    "import-favorites": "--import-favorites",
    "import-queue": "--import-queue",
    "import-annotations": "--import-annotations",
    "import-folder-skips": "--import-folder-skips",
}
ERRORS = {
    "busy": b"busy, close the other instance and retry",
    "changed": b"source or target changed, preview again",
    "conflict": b"conflict, existing data cannot be overwritten",
    "reply": b"confirmation rejected; preview again",
    "legacy": b"legacy source unavailable or invalid",
    "unmatched": b"cannot match each item uniquely, check the local library before importing",
    "unfinished": b"found an unfinished legacy operation",
    "storage": b"storage unavailable, check the files and free space",
    "journal": b"access denied or unfinished transaction",
    "invalid": b"requires an existing normal profile and a separate, explicit local directory",
    "damaged": b"found damaged data, preserve the originals",
    "preferences": b"found damaged or foreign preferences, preserve the originals",
}


def create(path, content=b""):
    with path.open("xb") as stream:
        stream.write(content)


def legacy_source(folder, *, unmatched_key=UNMATCHED_KEY):
    notes = folder / "notes"
    unmatched_stem = hashlib.sha256(unmatched_key).hexdigest()
    images = notes / "notes.attachments" / hashlib.sha256(b"notes").hexdigest()
    images.mkdir(parents=True, mode=0o700)
    for path in (folder / ".iris-instance.lock", folder / ".iris-profile-restore.lock",
                 notes / "notes.lock", images / ".lock"):
        create(path)
    create(folder / "settings.conf", SETTINGS)
    create(notes / "notes.md", MARKDOWN)
    create(notes / (unmatched_stem + ".lock"))
    create(notes / (unmatched_stem + ".md"), UNMATCHED)
    create(images / (FRAME_DIGEST + ".jpg"), FRAME)
    create(images / "unreferenced.jpg", OMITTED)


class MediaSample(NamedTuple):
    action: str
    name: str
    selected: bytes
    empty: bytes
    invalid: tuple[bytes, ...]


def media_samples(folder):
    """The URI is deliberately absent from the new library. No media access is granted."""
    uri = (folder / "未登记 #1.mkv").as_uri()
    key = uri.encode().hex().encode()
    record = key + b"\t1\t42.500\t120.000\n"
    item = {"uri": uri, "title": "Clip", "kind": "video"}
    queue = dict(version=1, order="sequential", items=[item, item])
    encoded = json.dumps(queue).encode()
    marks = json.dumps({uri: dict(rating=4, color="green", rejected=True, markers={})}).encode()
    rules = json.dumps(dict(version=1, folders={str(folder): dict(intro_seconds=10, outro_seconds=15)})).encode()
    return (
        MediaSample("import-annotations", "annotations.json", marks, b"{}",
                    (marks[:-1], marks.replace(b"green", b"invalid"))),
        MediaSample("import-folder-skips", "folder-skips.json", rules, b'{"version":1,"folders":{}}',
                    (rules[:-1], rules.replace(b'"version": 1', b'"version": 2'))),
        MediaSample("import-favorites", "records.tsv", record, record.replace(b"\t1\t", b"\t0\t"),
                    (record[:-1] + b"\tunknown\n", record + record, record[:-5])),
        MediaSample("import-queue", "queue.json", encoded, json.dumps(dict(queue, items=[])).encode(),
                    (encoded[:-1], json.dumps(dict(queue, version=2)).encode())),
    )


def receipt(line, phase, action, expected):
    """Match all fields against independently derived values before confirming."""
    error = f"unexpected {action} {phase} receipt"
    require(len(line) <= LIMIT and line.endswith(b"\n") and line.count(b"\n") == 1, error)
    items = line[:-1].split(b" ")
    require(items[:3] == [b"iris-next:", phase.encode(), b"action=" + action.encode()], error)
    pairs = items[3:]
    token = None
    if phase == "preview":
        require(pairs and re.fullmatch(rb"confirm=[0-9a-f]{64}", pairs[-1]), error)
        token = pairs.pop()[8:]
    fields = {key.encode() + b"=" + str(value).encode() for key, value in expected.items()}
    require(len(pairs) == len(fields) and set(pairs) == fields, error)
    return token


def rejected(code, out, err, reason):
    require(code == 1 and not out, "maintenance operation did not stop on error")
    require(err == b"iris-next-dev: profile maintenance " + ERRORS[reason] + b"\n",
            f"expected a sanitized {reason} error")


def read_note(folder, identity, *, stem="notes", markdown=MARKDOWN):
    """Read the actual SQLite snapshot without creating any journal or sidecar."""
    uri = (folder / DATABASE).as_uri() + "?mode=ro&immutable=1"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        db.execute("PRAGMA trusted_schema=OFF")
        require(db.execute("PRAGMA integrity_check(1)").fetchone() == ("ok",)
                and db.execute("PRAGMA application_id").fetchone() == (int.from_bytes(b"IRIS", "big"),)
                and db.execute("SELECT slot,profile,revision FROM state").fetchmany(2) == [(1, identity, 1)],
                "wrong or incomplete database snapshot")
        rows = db.execute("SELECT collection,key,revision,value FROM records").fetchmany(2)
        require(len(rows) == 1, "expected exactly one imported note")
        collection, key, revision, raw = rows[0]
        expected_key = hashlib.sha256(b"iris legacy note" + identity.to_bytes(8, "big") + stem.encode()).hexdigest()[:32]
        require(collection == 3 and revision == 1 and key == expected_key
                and type(raw) is bytes and len(raw) < 4096
                and db.execute("SELECT collection,key,revision,previous FROM changes").fetchmany(2)
                == [(3, key, 1, None)], "note revision or change marker mismatch")
    document = restart.parse_evidence_json(raw)
    digest = hashlib.sha256(markdown).hexdigest()
    owner = list(bytes.fromhex(key))
    card = dict(profile=identity, id=owner, assets=owner, conflict_of=None, media=None,
                legacy_digest=None if stem == "notes" else stem)
    require(json.dumps(document, sort_keys=True) == json.dumps(dict(card=card, digest=digest), sort_keys=True),
            "note index does not match its original")
    return key, raw


def check_originals(folder, expected):
    files = snapshot(folder)
    require(files.keys() == {Path("."), *map(Path, expected)}, "unexpected original or private file")
    for name, content in expected.items():
        path = folder / name
        require(path.is_file() and path.stat().st_size == len(content) and path.read_bytes() == content,
                "original bytes changed")


def review(player, args, action, preview, *, completed=None, decision="confirm", between=None, watch=()):
    """Validate a fresh preview on the same pipe that supplies the decision.

    The test can replace an input between preview and confirmation. The player
    must leave the resulting state untouched when the decision is rejected.
    """
    stale = decision == "confirm" and completed is None
    require(decision == "confirm" or completed is None, "unexpected completion for a rejected decision")
    require(not stale or between is not None, "expected a completion report or a deliberate stale preview")
    def observed():
        return tuple(snapshot(folder) for folder in (player.case, *watch))

    before = observed()
    with subprocess.Popen([player.binary, *args], cwd=player.root, env=player.env,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          bufsize=0) as child:
        watchdog = threading.Timer(40, child.kill)
        watchdog.start()
        try:
            line = child.stdout.readline(LIMIT + 1)
            token = receipt(line, "preview", action, preview)
            require(child.poll() is None and before == observed(),
                    "preview changed data or exited before a decision")
            require(token not in player.used, "reused a previous confirmation")
            player.used.add(token)
            if between is not None:
                between()
            prior = observed()
            require(child.poll() is None, "preview exited before a decision")
            if stale:
                require(prior != before, "stale preview test did not change the input")
            else:
                require(prior == before, "preview changed data before a decision")
            if decision == "confirm":
                command = b"confirm " + token + b"\n"
            elif decision == "truncated":
                command = b"confirm " + token
            elif decision == "cancel":
                command = b"cancel\n"
            elif decision == "eof":
                command = b""
            else:
                require(isinstance(decision, bytes) and decision in player.used and decision != token,
                        "invalid replay test")
                command = b"confirm " + decision + b"\n"
            out, err = child.communicate(command, timeout=15)
            if completed is None and decision not in ("cancel", "eof"):
                rejected(child.returncode, out, err, "changed" if stale else "reply")
            else:
                require(child.returncode == 0 and not err, f"{action} did not close cleanly")
                if decision in ("cancel", "eof"):
                    receipt(out, "cancelled", action, {})
                else:
                    receipt(out, "completed", action, completed)
            if completed is None:
                require(prior == observed(), "cancelled or rejected operation wrote data")
            return token
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=10)
            watchdog.cancel()
            watchdog.join(timeout=1)


class Maintenance(restart.Player):
    def __init__(self, binary, root, env):
        super().__init__(binary, root, env)
        # The two legacy SHA-256 components alone take 128 characters.
        # Keep the probe scaffolding small on Windows without shortening
        # either identity or changing the caller's temporary directory.
        self.case = root / "m"
        self.case.mkdir(mode=0o700)
        self.parent = self.case / "Next 独立资料"
        self.parent.mkdir(mode=0o700)
        self.profile = self.parent / "iris-next"
        self.old = self.case / "旧资料"
        self.archive = self.case / "备份 #1"
        self.archive.mkdir(mode=0o700)
        self.used = set()

    def args(self, action, *, folder=None, parent=None, stem="notes"):
        source = self.old if action.startswith("import-") else self.archive
        return ["--profile-dir", parent or self.parent, OPTIONS[action], folder or source,
                *([stem] if action == "import-note" else [])]

    def deny(self, action, reason, *, explain=False, **paths):
        before = snapshot(self.case)
        args = self.args(action, **paths)
        if explain:
            args.append("--explain")
        result = subprocess.run([self.binary, *args], cwd=self.root, env=self.env,
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=15)
        rejected(result.returncode, result.stdout, result.stderr, reason)
        require(before == snapshot(self.case), "failed preflight changed data")

    def reopen(self, *, busy=False, parent=None):
        before = snapshot(self.case)
        result = self.run("--profile-dir", parent or self.parent, "--verify-profile", rejected=busy)
        if busy:
            require(b"selected profile already in use" in result, "maintenance did not own the profile")
        else:
            require(result == b"iris-next: profile verified\n", "ordinary profile did not reopen")
        require(before == snapshot(self.case), "ordinary verification changed data")

    def initialize(self, parent):
        output = self.run("--profile-dir", parent, "--init-profile")
        require(output == b"iris-next: profile initialized\n", "ordinary initialization failed")
        return int(restart.check_initialized(parent / "iris-next").splitlines()[-1])

    def admission(self):
        before = snapshot(self.case)
        for args in (["--dev-profile", self.parent], ["--probe-profile", self.parent, "inspect"]):
            denial = self.run(*args, rejected=True)
            require(b"usage: iris " in denial, "maintenance must use an ordinary binary")
        request = self.args("backup")
        for args in (request[2:], request + ["clip.y4m"], request + ["--safe-mode"],
                     ["--safe-mode", *request], ["--check-startup", *request],
                     ["--private-window", *request], ["--probe-video", *request],
                     request[:2] + ["--portable", *request[2:]], request[:-1] + ["relative"],
                     self.args("import-favorites") + ["--confirm"], self.args("import-queue")[:-1],
                     self.args("import-note", stem="../notes"), self.args("import-note")[:-1]):
            self.run(*args, rejected=True)
        require(before == snapshot(self.case), "invalid arguments selected a profile")

    def imports(self, identity):
        prefs = "import-preferences"
        note = "import-note"
        preferences = dict(status="ready", differences=2, omitted=4,
                           source_bytes=len(SETTINGS), write_bytes=len(PREFERENCES))
        size = len(MARKDOWN) + len(FRAME)
        original = dict(status="ready", issues=1, missing_frames=1, damaged_frames=0,
                        unmatched="false", source_bytes=size, write_bytes=size)
        token = review(self, self.args(prefs), prefs, preferences, decision="cancel")
        review(self, self.args(prefs), prefs, preferences, decision=token)
        review(self, self.args(note), note, original, decision="eof")
        review(self, self.args(note), note, original, decision="truncated")
        for lock in (".iris-instance.lock", ".iris-profile-restore.lock"):
            with restart.writer_lock(self.old / lock):
                self.deny(prefs, "busy")
                self.deny(note, "busy")

        replacement = self.case / "swap"
        shutil.copytree(self.old, replacement)

        def change_source():
            path = replacement / "notes" / "notes.md"
            path.rename(replacement / "saved.md")
            create(path, MARKDOWN)

        review(self, self.args(note, folder=replacement), note, original, between=change_source)
        review(self, self.args(prefs), prefs, preferences, completed=dict(outcome="imported"),
               between=lambda: self.reopen(busy=True))
        settings = self.profile / "settings.toml"
        require(settings.read_bytes() == PREFERENCES and
                tomllib.loads(settings.read_text(encoding="utf-8")) == dict(seek_step=2.5, resume_playback=False),
                "unsupported legacy settings were imported")
        review(self, self.args(note), note, original, completed=dict(outcome="imported"))
        self.reopen()
        # A selective import leaves permissions, caches and old settings behind.
        require({path.name for path in self.profile.iterdir()}
                == {DATABASE, "profile.id", "profile.lock", "library.writer", "settings.toml", "works"},
                "unexpected file after import")
        before = snapshot(self.case)
        for action, fields in [(prefs, dict(preferences, differences=0)), (note, original)]:
            review(self, self.args(action), action, dict(fields, status="already-matches", write_bytes=0),
                   completed=dict(outcome="already-matches"))
        require(snapshot(self.case) == before, "repeat import rewrote matching data")
        self.attachment_recovery(identity, replacement, original)
        (replacement / "settings.conf").write_bytes(b"seek_step=8\n")
        self.deny(prefs, "conflict", folder=replacement)
        (replacement / "settings.conf").write_bytes(b"seek_step=8")
        self.deny(prefs, "legacy", folder=replacement)
        (replacement / "notes" / "notes.md").write_bytes(b"another edit")
        self.deny(note, "conflict", folder=replacement)
        create(replacement / ".iris-portable-import")
        self.deny(note, "unfinished", folder=replacement)

    def attachment_recovery(self, identity, replacement, original):
        # One damaged attachment and one missing attachment. Recover the text
        # first, then import just the verified frame without rewriting the note.
        primary = snapshot(self.profile)
        parent = self.case / "d"
        parent.mkdir(mode=0o700)
        other = self.initialize(parent)
        require(other != identity, "profile identity reused")
        profile = parent / "iris-next"
        note = "import-note"
        args = self.args(note, folder=replacement, parent=parent)
        images = replacement / "notes" / "notes.attachments" / hashlib.sha256(b"notes").hexdigest()
        (images / (FRAME_DIGEST + ".jpg")).write_bytes(FRAME[:-1])
        damaged = dict(original, issues=2, damaged_frames=1,
                       source_bytes=len(MARKDOWN) + len(FRAME) - 1, write_bytes=len(MARKDOWN))
        with restart.writer_lock(images / ".lock"):
            self.deny(note, "busy", folder=replacement, parent=parent)
        source = snapshot(replacement)
        review(self, args, note, damaged, decision="cancel")
        review(self, args, note, damaged, completed=dict(outcome="imported"))
        require(snapshot(replacement) == source, "import replaced a damaged source attachment")
        self.reopen(parent=parent)
        key, _ = read_note(profile, other)
        body = f"{key}-{hashlib.sha256(MARKDOWN).hexdigest()}.md"
        works = profile / "works"
        check_originals(works, {body: MARKDOWN})
        before = snapshot(profile)
        review(self, self.args(note, parent=parent), note, dict(original, write_bytes=len(FRAME)),
               completed=dict(outcome="imported"))
        self.reopen(parent=parent)
        after = snapshot(profile)
        require(all(after[name] == before[name] for name in (Path(DATABASE), Path("works") / body)),
                "retry replaced the note or index")
        check_originals(works, {body: MARKDOWN, f"{key}-{FRAME_DIGEST}.jpg": FRAME})
        require(snapshot(self.profile) == primary, "attachment recovery crossed profiles")

    def independent_imports(self, identity):
        """A second profile starts with an unbound media note and broken preferences."""
        parent = self.case / "p"
        parent.mkdir(mode=0o700)
        other = self.initialize(parent)
        require(other != identity, "profile identity reused")
        profile = parent / "iris-next"
        original = snapshot(self.profile)
        old = self.case / "s"
        legacy_source(old)
        paths = dict(parent=parent, folder=old)
        preferences = old / "settings.conf"
        preferences.write_bytes(SETTINGS[:-1])
        self.deny("import-preferences", "legacy", **paths)
        note = "import-note"
        fields = dict(status="ready", issues=0, damaged_frames=0, missing_frames=0, unmatched="true",
                      source_bytes=len(UNMATCHED), write_bytes=len(UNMATCHED))
        selected = self.args(note, stem=UNMATCHED_STEM, **paths)
        with restart.writer_lock(old / "notes" / (UNMATCHED_STEM + ".lock")):
            self.deny(note, "busy", stem=UNMATCHED_STEM, **paths)
        source = snapshot(old)
        token = review(self, selected, note, fields, decision="cancel")
        self.reopen(parent=parent)
        restart.check_initialized(profile)
        review(self, selected, note, fields, completed=dict(outcome="imported"))
        self.reopen(parent=parent)
        require(source == snapshot(old) and not (profile / "settings.toml").exists(),
                "note import touched source data or preferences")
        key, _ = read_note(profile, other, stem=UNMATCHED_STEM, markdown=UNMATCHED)
        body = f"{key}-{hashlib.sha256(UNMATCHED).hexdigest()}.md"
        check_originals(profile / "works", {body: UNMATCHED})
        before = snapshot(profile)
        review(self, selected, note, dict(fields, status="already-matches", write_bytes=0),
               completed=dict(outcome="already-matches"))
        require(snapshot(profile) == before, "repeat import replaced or rebound an unlinked note")

        # Damaged Markdown cannot prevent importing independently valid preferences.
        preferences.write_bytes(SETTINGS)
        broken = old / "notes" / "notes.md"
        for damaged in (b"\xff", b"one\x00two"):
            broken.write_bytes(damaged)
            self.deny(note, "legacy", **paths)
        prefs = "import-preferences"
        options = dict(status="ready", differences=2, omitted=4,
                       source_bytes=len(SETTINGS), write_bytes=len(PREFERENCES))
        source = snapshot(old)
        review(self, self.args(prefs, **paths), prefs, options, decision=token)
        review(self, self.args(prefs, **paths), prefs, options, completed=dict(outcome="imported"))
        self.reopen(parent=parent)
        target = profile / "settings.toml"
        require(target.read_bytes() == PREFERENCES and snapshot(old) == source,
                "settings import copied unrelated data or changed the source")
        after = snapshot(profile)
        require(after.keys() == before.keys() | {Path("settings.toml")} and
                all(after[key] == value for key, value in before.items() if key != Path(".")),
                "settings import modified another record")

        # Both copies have independent edits. The conflict may not replace
        # either the selected preferences or the already imported original.
        edited = PREFERENCES.replace(b"2.5", b"7.5")
        review(self, self.args(prefs, **paths), prefs,
               dict(options, status="already-matches", differences=0, write_bytes=0),
               between=lambda: target.write_bytes(edited))
        preferences.write_bytes(SETTINGS.replace(b"2.5", b"8.5"))
        (old / "notes" / (UNMATCHED_STEM + ".md")).write_bytes(b"old-side edit\n")
        self.deny(prefs, "conflict", **paths)
        self.deny(note, "conflict", stem=UNMATCHED_STEM, **paths)
        self.reopen(parent=parent)
        require(target.read_bytes() == edited, "import discarded the newer local preferences")
        read_note(profile, other, stem=UNMATCHED_STEM, markdown=UNMATCHED)
        check_originals(profile / "works", {body: UNMATCHED})
        require(snapshot(self.profile) == original, "second import wrote the first profile")

    def explain_media(self, action, folder, content, rows, duplicates=0):
        # This synthetic library contains no media. All selected items must
        # be reported separately, including repeated occurrences, in order.
        before = snapshot(self.case)
        args = self.args(action, folder=folder)
        result = subprocess.run([self.binary, *args, "--explain"], cwd=self.root, env=self.env,
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=15)
        count = len(rows)
        status = "conflict" if count else "already-matches"
        expected = (f"iris-next: inspection action={action} status={status} source_bytes={len(content)} "
                    f"items={count} unmatched={count} offline=0 duplicates={duplicates}\n")
        for number, reason, step in rows:
            expected += f"iris-next: unmatched row={number} reason={reason} next={step}\n"
        require(result.returncode == 0 and not result.stderr and result.stdout == expected.encode(),
                "media inspection did not return the exact private, non-authorizing report")
        require(before == snapshot(self.case), "inspection changed data")

    def media_imports(self):
        # This profile contains works but no library registration. A frozen
        # URI cannot confer access or create a match, even for a local path.
        folder = self.case / "v"
        legacy_source(folder)
        samples = media_samples(folder)
        for sample in samples:
            path = folder / sample.name
            create(path.with_suffix(".lock"))
            create(path, sample.selected)
        before = snapshot(self.profile)
        for sample in samples:
            action = sample.action
            args = self.args(action, folder=folder)
            path = folder / sample.name
            self.deny(action, "unmatched", folder=folder)
            local = ("not-indexed", "gallery-add-folder")
            if action in ("import-annotations", "import-folder-skips"):
                self.explain_media(action, folder, sample.selected, [(1, *local)])
            elif action == "import-favorites":
                self.explain_media(action, folder, sample.selected, [(1, *local)])
                # Source line numbers must include filtered-out rows.
                skipped = b"file:///not-selected.mkv".hex().encode() + b"\t0\t0.000\t0.000\n"
                remote = b"https://example.invalid/private".hex().encode() + b"\t1\t0.000\t0.000\n"
                data = skipped + sample.selected + remote
                path.write_bytes(data)
                self.explain_media(action, folder, data, [(2, *local), (3, "non-local", "keep-original")])
            else:
                self.explain_media(action, folder, sample.selected, [(1, *local), (2, *local)], duplicates=1)
            with restart.writer_lock(path.with_suffix(".lock")):
                self.deny(action, "busy", folder=folder)
                self.deny(action, "busy", explain=True, folder=folder)
            for content in sample.invalid:
                path.write_bytes(content)
                self.deny(action, "legacy", folder=folder)
                self.deny(action, "legacy", explain=True, folder=folder)

            # Zero favorites and an empty queue are valid, independent
            # selections. Recheck the actual file even for a no-op.
            path.write_bytes(sample.empty)
            self.explain_media(action, folder, sample.empty, [])
            fields = dict(status="already-matches", items=0, source_bytes=len(sample.empty),
                          offline=0, duplicates=0, unmatched=0)
            review(self, args, action, fields, decision="cancel")

            def replace_input(current=path, content=sample.empty):
                current.rename(self.case / current.name)
                create(current, content)

            review(self, args, action, fields, between=replace_input)
            same = snapshot(self.case)
            review(self, args, action, fields, completed=dict(outcome="already-matches"))
            self.reopen()
            require(snapshot(self.case) == same, "an empty selection created or modified data")
        create(folder / ".iris-portable-import")
        for sample in samples:
            self.deny(sample.action, "unfinished", folder=folder)
            self.deny(sample.action, "unfinished", explain=True, folder=folder)
        require(snapshot(self.profile) == before, "unresolved or empty media changed the library")

    def preference_copies(self, identity):
        """Exercise the separate v2 preference copy in a fresh profile only."""
        main = snapshot(self.profile)
        library_copy = snapshot(self.archive)
        parent = self.case / "c"
        folder = self.case / "偏好 #1"
        parent.mkdir(mode=0o700)
        folder.mkdir(mode=0o700)
        other = self.initialize(parent)
        require(other != identity, "preference copy profile identity reused")
        root = parent / "iris-next"
        source = root / "settings.toml"
        saved = folder / "preferences.backup.json"
        take, put = "backup-preferences", "restore-preferences"
        backup = self.args(take, folder=folder, parent=parent)
        restore = self.args(put, folder=folder, parent=parent)
        prefs = "import-preferences"
        review(self, self.args(prefs, parent=parent), prefs,
               dict(status="ready", differences=2, omitted=4,
                    source_bytes=len(SETTINGS), write_bytes=len(PREFERENCES)),
               completed=dict(outcome="imported"))
        require(source.read_bytes() == PREFERENCES, "unexpected original preferences")
        original = PREFERENCES + b"[future]\nopaque='" + OMITTED + b"'\n"
        source.write_bytes(original)
        before = snapshot(root)

        # Independently calculate the v2 payload, byte quota and digest.
        def encode(value):
            return json.dumps(value, separators=(",", ":")).encode("ascii")

        values = dict(seek_step=2.5, resume_playback=False, simultaneous_playback=True,
                      remember_window_size=True, always_on_top_mode="never",
                      open_window_size="default", fit_window_to_video=False,
                      frameless_window=False, fullscreen_hide_ms=2000,
                      theme="graphite", ui_size="standard", language="zh",
                      ui_font="iris", mono_font="iris", timeline_style="energy",
                      timeline_visibility="always", dock_style="docked",
                      sidebar_side="right", sidebar_edge_reveal=False,
                      end_behavior="pause", hold_speed=200, speed_step=10,
                      single_window=False, hardware_decoding=True,
                      screenshot_format="png", screenshot_subtitles=True,
                      start_window="inherit", music_mode_fit=False,
                      fine_tools=False, osd_position="top_center",
                      fullscreen_clock="off", screenshot_dir="",
                      screenshot_clipboard=False, photo_default_view="fit",
                      photo_dblclick="actual", photo_filmstrip=True,
                      sub_lang="auto", sub_font="", sub_border=3.0,
                      sub_shadow=0.0, sub_bg_opacity=0, ass_override="scale",
                      audio_pitch=True, audio_passthrough="off", audio_gain=0.0,
                      downmix_normalize=False, downmix_lfe=False,
                      downmix_center=0.0, downmix_surround=0.0,
                      secondary_sub_pos=0)
        payload = dict(version=2, profile=other, preferences=values)
        record = encode(dict(payload=payload, digest=list(hashlib.sha256(encode(payload)).digest())))
        fields = dict(status="ready", source_bytes=len(original), write_bytes=len(record), omitted=1)
        token = review(self, backup, take, fields, decision="cancel")
        review(self, backup, take, fields, decision=token)
        review(self, backup, take, fields, completed=dict(outcome="backed-up"),
               between=lambda: self.reopen(parent=parent, busy=True))
        require(before == snapshot(root) and list(folder.iterdir()) == [saved]
                and saved.read_bytes() == record, "preference copy changed data or exported extra fields")
        self.deny(put, "preferences", folder=folder)
        self.deny(take, "conflict", parent=parent, folder=self.archive)
        same = snapshot(self.case)
        review(self, backup, take, dict(fields, status="already-matches", write_bytes=0),
               completed=dict(outcome="already-matches"))
        require(snapshot(self.case) == same, "matching backup was replaced")

        source.rename(self.case / "original-settings.toml")
        expected = b"".join(key.encode() + b" = " + encode(value) + b"\n"
                            for key, value in sorted(values.items()))
        fields = dict(status="ready", source_bytes=len(record), write_bytes=len(expected), omitted=0)
        review(self, restore, put, fields, decision="cancel")

        def replace_copy():
            saved.rename(self.case / "first-copy.json")
            create(saved, record)

        review(self, restore, put, fields, between=replace_copy)
        review(self, restore, put, fields, between=lambda: create(source, b"seek_step=20\n"))
        self.deny(put, "conflict", parent=parent, folder=folder)
        self.deny(take, "conflict", parent=parent, folder=folder)
        source.rename(self.case / "competing-settings.toml")
        copy = snapshot(folder)
        review(self, restore, put, fields, completed=dict(outcome="restored"))
        self.reopen(parent=parent)
        require(tomllib.loads(source.read_text(encoding="utf-8")) == values,
                "preference restore lost values or replayed an unrelated field")
        same = snapshot(self.case)
        review(self, restore, put, dict(fields, status="already-matches", write_bytes=0),
               completed=dict(outcome="already-matches"))
        require(snapshot(self.case) == same and snapshot(folder) == copy,
                "preference retry rewrote the backup or settings")
        after = snapshot(root)
        for item in [Path(DATABASE), Path("profile.id"), Path("profile.lock"), Path("library.writer")]:
            require(before[item] == after[item], "preference operation changed the library or identity")
        require(main == snapshot(self.profile) and library_copy == snapshot(self.archive),
                "preference operation crossed profiles or changed the library archive")

    def backup_and_recover(self, identity):
        row = read_note(self.profile, identity)
        key, _ = row
        markdown = f"{key}-{hashlib.sha256(MARKDOWN).hexdigest()}.md"
        frame = f"{key}-{FRAME_DIGEST}.jpg"
        detached = f"{key}-{hashlib.sha256(DETACHED).hexdigest()}.md"
        live = {markdown: MARKDOWN, frame: FRAME}
        originals = {**live, detached: DETACHED}
        works = self.profile / "works"
        check_originals(works, live)
        create(works / detached, DETACHED)
        create(works / "loose.txt", OMITTED)
        db = self.profile / DATABASE
        size = sum(map(len, originals.values()))
        report = dict(revision=1, notes=1, drafts=0, missing_frames=1, detached=1,
                      unrecognized=1, skipped=0, already_present=0, to_copy=3,
                      write_bytes=db.stat().st_size + size)
        source = dict(revision=1, notes=1, drafts=0, files=4,
                      source_bytes=report["write_bytes"] + len(OMITTED))
        before = snapshot(self.profile)
        self.deny("backup", "invalid", folder=works)
        review(self, self.args("backup"), "backup", source, decision="cancel")
        changed = self.case / "changed-backup"
        changed.mkdir(mode=0o700)
        review(self, self.args("backup", folder=changed), "backup", source,
               between=lambda: create(changed / "new-file", b"local edit"))
        review(self, self.args("backup"), "backup", source, completed=report)
        require(before == snapshot(self.profile), "backup modified the selected profile")
        require({path.name for path in self.archive.iterdir()} == {DATABASE, "works"},
                "backup included an unrelated file")
        check_originals(self.archive / "works", originals)
        require(read_note(self.archive, identity) == row, "backup changed the note index")
        archive = snapshot(self.archive)
        self.deny("backup", "conflict")
        self.deny("restore", "conflict")

        # Simulate missing local files in this temporary fixture only. A repair
        # must recover the live note without also publishing its earlier version.
        saved = self.case / "displaced"
        saved.mkdir(mode=0o700)
        for name in [markdown, detached]:
            (works / name).rename(saved / name)
        repair = dict(report, unrecognized=0, already_present=1, to_copy=1, write_bytes=len(MARKDOWN))
        review(self, self.args("repair"), "repair", repair, decision="cancel")
        review(self, self.args("repair"), "repair", repair,
               between=lambda: create(works / markdown, b"new local edit"))
        self.deny("repair", "conflict")
        (works / markdown).rename(saved / "local-edit")
        review(self, self.args("repair"), "repair", repair, completed=repair)
        check_originals(works, {**live, "loose.txt": OMITTED})
        repaired = snapshot(self.profile)
        require(all(repaired[name] == before[name] for name in (Path(DATABASE), Path("works") / frame)),
                "repair replaced the database or an existing frame")
        matched = dict(repair, already_present=2, to_copy=0, write_bytes=0)
        review(self, self.args("repair"), "repair", matched, completed=matched)
        require(snapshot(self.profile) == repaired, "repeated repair rewrote matching originals")
        self.reopen()

        other = self.case / "other"
        other.mkdir(mode=0o700)
        require(self.initialize(other) != identity, "profile identity reused")
        (other / "iris-next" / DATABASE).rename(saved / "other.sqlite3")
        self.deny("restore", "changed", parent=other)

        db.rename(saved / DATABASE)
        works.rename(saved / "works")
        self.deny("repair", "storage")
        restore = dict(report, unrecognized=0, write_bytes=(self.archive / DATABASE).stat().st_size + size)
        review(self, self.args("restore"), "restore", restore, decision="cancel")
        replaced = self.case / "replaced-backup"
        shutil.copytree(self.archive, replaced)

        def replace_original():
            original = replaced / "works" / markdown
            original.rename(saved / "backup-copy.md")
            create(original, MARKDOWN)

        review(self, self.args("restore", folder=replaced), "restore", restore, between=replace_original)
        create(replaced / (DATABASE + "-journal"))
        self.deny("restore", "journal", folder=replaced)
        (replaced / (DATABASE + "-journal")).rename(saved / "journal")
        (replaced / DATABASE).write_bytes(b"incomplete")
        self.deny("restore", "damaged", folder=replaced)
        # Model an interrupted restore. An identical validated frame can be
        # reused, without copying it a second time or replacing the inode.
        works.mkdir(mode=0o700)
        create(works / frame, FRAME)
        existing = snapshot(works)[Path(frame)]
        retry = dict(restore, already_present=1, to_copy=2, write_bytes=restore["write_bytes"] - len(FRAME))
        review(self, self.args("restore"), "restore", retry, completed=retry)
        check_originals(works, originals)
        require(snapshot(works)[Path(frame)] == existing, "restore replaced a matching frame")
        require(read_note(self.profile, identity) == row, "restored database lost the note")
        restored = snapshot(self.profile)
        for name in ["profile.id", "profile.lock", "library.writer", "settings.toml"]:
            require(restored[Path(name)] == before[Path(name)], "restore replaced a local profile file")
        self.deny("restore", "conflict")
        require(snapshot(self.archive) == archive, "maintenance modified its backup")

    def verify(self):
        legacy_source(self.old)
        legacy_before = snapshot(self.old)
        self.admission()
        identity = self.initialize(self.parent)
        self.imports(identity)
        self.independent_imports(identity)
        self.media_imports()
        self.backup_and_recover(identity)
        self.reopen()
        self.preference_copies(identity)
        require(snapshot(self.old) == legacy_before, "old source changed during maintenance")
        require(not list(self.root.glob("iris-next-dev-*")), "startup scope leaked")


def run(binary, mpv_lib_dir=None):
    binary = binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="im-") as tmp:
        root = Path(tmp).resolve(strict=True)
        env = restart.environment("windows" if os.name == "nt" else "profile", root, os.environ)
        if sys.platform.startswith("linux"):
            env = restart.linux_player_environment(binary, env, mpv_lib_dir)
        Maintenance(binary, root, env).verify()


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--ordinary-bin", type=Path, required=True)
    parser.add_argument("--mpv-lib-dir", type=Path, help="explicit Linux development library directory")
    args = parser.parse_args()
    run(args.ordinary_bin, args.mpv_lib_dir)
    print("profile-maintenance: preferences, notes, media checks, cancellation, backup, repair and restore passed")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, RuntimeError, sqlite3.Error, subprocess.SubprocessError) as error:
        reason = error if isinstance(error, RuntimeError) else type(error).__name__
        print(f"profile-maintenance failed: {reason}", file=sys.stderr)
        sys.exit(1)
