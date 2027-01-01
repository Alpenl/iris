"""End-to-end verification of frozen 0.0.67 marks, folder rules, notes and history
acceptance samples against the real Iris Next ordinary binary (`iris-data` importer).

Runs entirely in private temporary directories with isolated environment variables.
Never opens real user profiles. Verifies the SHA-256 digests of the synthetic
media and legacy originals before and after the import scenarios.
"""
import argparse
from contextlib import closing
from hashlib import sha256
import json
import os
from pathlib import Path
import sqlite3
import struct
import subprocess
import sys
import tempfile

import run

probe = run.probe
restart = probe.restart

COLLECTION_LIBRARY = 1
COLLECTION_PHOTO_MARKS = 2
COLLECTION_NOTES = 3
COLLECTION_PROGRESS = 5
COLLECTION_QUEUE = 6
COLLECTION_TIME_MARKERS = 7


def _literal_uri_byte(byte: int) -> bool:
    return 0x21 <= byte <= 0x7E and byte not in b'"#%<>?^\\`{}'


def frozen_local_uri(path: Path) -> str:
    """Match crates/iris-data/src/import/media/frozen.rs::local_uri."""
    raw = str(path)
    if os.name == "nt":
        if raw.startswith("\\\\?\\"):
            raw = raw[4:]
        probe.require(len(raw) >= 3 and raw[0].isalpha() and raw[1:3] == ":\\", "expected Windows drive path")
        uri = [f"file:///{raw[0].upper()}:/"]
        tail = raw[3:]
        sep = ord("\\")
    else:
        probe.require(raw.startswith("/"), "expected POSIX absolute path")
        uri = ["file:///"]
        tail = raw[1:]
        sep = ord("/")
    for byte in tail.encode("utf-8"):
        if byte == sep:
            uri.append("/")
        elif byte == ord("\\"):
            raise RuntimeError("unexpected backslash in path")
        elif _literal_uri_byte(byte):
            uri.append(chr(byte))
        else:
            uri.append(f"%{byte:02X}")
    return "".join(uri)


def rust_os_name(platform: str | None = None) -> str:
    plat = platform or sys.platform
    if plat == "darwin":
        return "macos"
    if plat.startswith("linux"):
        return "linux"
    if plat == "win32":
        return "windows"
    raise RuntimeError(f"unsupported platform {plat}")


def checkpoint_digest(parts: list[bytes]) -> bytes:
    """Match crates/iris-base/src/fs_util/new_file/checkpoint.rs::checkpoint_digest."""
    hasher = sha256()
    for part in parts:
        hasher.update(len(part).to_bytes(8, "big"))
        hasher.update(part)
    return hasher.digest()


def directory_id(profile_id: int, parent: Path, *, platform: str | None = None) -> bytes:
    """Match crates/iris-data/src/library/folders.rs::directory_id."""
    os_name = rust_os_name(platform)
    if os_name == "windows":
        native = str(parent).encode("utf-16-le")
    else:
        native = os.fsencode(parent)
    return checkpoint_digest([
        b"iris/local-folder-skip/v1",
        os_name.encode("ascii"),
        profile_id.to_bytes(8, "little"),
        native,
    ])


def decode_time_markers(blob: bytes) -> tuple[str, list[dict]]:
    """Independently decode crates/iris-core/src/history.rs::TimeMarker::encode."""
    probe.require(len(blob) >= 67 and blob[0] == 1, "invalid marker header")
    digest = blob[1:65].decode("ascii")
    probe.require(len(digest) == 64 and all(c in "0123456789abcdef" for c in digest), "invalid marker digest")
    (count,) = struct.unpack_from("<H", blob, 65)
    offset = 67
    items = []
    for _ in range(count):
        probe.require(offset + 8 <= len(blob), "truncated marker timestamp")
        (position_ms,) = struct.unpack_from("<Q", blob, offset)
        offset += 8
        fields = []
        for _ in range(3):
            probe.require(offset + 2 <= len(blob), "truncated marker field length")
            (length,) = struct.unpack_from("<H", blob, offset)
            offset += 2
            probe.require(offset + length <= len(blob), "truncated marker field body")
            fields.append(blob[offset:offset + length].decode("utf-8"))
            offset += length
        items.append(dict(id=fields[0], position_ms=position_ms, label=fields[1], color=fields[2]))
    probe.require(offset == len(blob), "unexpected trailing marker bytes")
    return digest, items


def decode_folder_skip(expected_digest: bytes, blob: bytes) -> tuple[int, int]:
    """Independently decode crates/iris-data/src/library/folders.rs::encode."""
    probe.require(len(blob) == 40 and blob[:4] == b"FS01", "invalid folder-skip header")
    probe.require(blob[4:36] == expected_digest, "folder-skip directory digest mismatch")
    return struct.unpack_from("<HH", blob, 36)


def sha256_tree(root: Path) -> dict[str, str]:
    digests = {}
    for path in sorted(root.rglob("*")):
        if path.is_file():
            digests[path.relative_to(root).as_posix()] = sha256(path.read_bytes()).hexdigest()
    return digests


def read_db(profile_root: Path) -> tuple[int, int, dict[tuple[int, str], tuple[int, bytes]]]:
    uri = (profile_root / probe.DATABASE).as_uri() + "?mode=ro&immutable=1"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        db.execute("PRAGMA trusted_schema=OFF")
        probe.require(db.execute("PRAGMA integrity_check(1)").fetchone() == ("ok",), "sqlite integrity check failed")
        row = db.execute("SELECT profile, revision FROM state WHERE slot=1").fetchone()
        probe.require(row is not None, "missing profile state row")
        profile_id, revision = int(row[0]), int(row[1])
        records = {
            (int(col), str(key)): (int(rev), bytes(val))
            for col, key, rev, val in db.execute("SELECT collection, key, revision, value FROM records")
        }
    return profile_id, revision, records


def seed_library_entries(profile_root: Path, profile_id: int, entries: list[dict]) -> None:
    """Populate Collection::Library rows inside a freshly initialized disposable test profile.

    Immediately verified via `iris --verify-profile` by the caller so schema::inspect
    and LibraryIndex::open confirm full compatibility.
    """
    db_path = profile_root / probe.DATABASE
    with closing(sqlite3.connect(db_path)) as db:
        db.execute("PRAGMA foreign_keys=ON")
        row = db.execute("SELECT profile, revision FROM state WHERE slot=1").fetchone()
        probe.require(row == (profile_id, 0), "expected a fresh revision-0 database")
        next_rev = 1
        header = json.dumps({"profile": profile_id, "count": len(entries)}, separators=(",", ":")).encode("utf-8")
        rows = [(COLLECTION_LIBRARY, "head", next_rev, header)]
        for index, item in enumerate(entries, start=1):
            stored = {
                "revision": item.get("revision", 1),
                "location": {
                    "Local": {
                        "path": str(item["path"]),
                        "object": None,
                        "digest": list(item["digest"]),
                        "captured": None,
                    }
                },
                "title": item["path"].name,
                "available": item.get("available", True),
                "favorite": False,
                "bookmarked": False,
                "last_opened": None,
            }
            payload = json.dumps(stored, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
            rows.append((COLLECTION_LIBRARY, f"entry/{index}", next_rev, payload))
        with db:
            for col, key, rev, val in rows:
                db.execute("INSERT INTO records(collection,key,revision,value) VALUES(?,?,?,?)", (col, key, rev, val))
                db.execute("INSERT INTO changes(collection,key,revision,previous) VALUES(?,?,?,NULL)", (col, key, rev))
            db.execute("UPDATE state SET revision=? WHERE slot=1 AND revision=0", (next_rev,))


def _run_explain(player: probe.Maintenance, action: str, parent: Path, folder: Path) -> bytes:
    args = player.args(action, parent=parent, folder=folder) + ["--explain"]
    result = subprocess.run([player.binary, *args], cwd=player.root, env=player.env,
                            stdin=subprocess.DEVNULL, capture_output=True, timeout=15)
    probe.require(result.returncode == 0 and not result.stderr,
                  f"{action} --explain failed: rc={result.returncode} err={result.stderr!r}")
    return result.stdout


def _expect_explain(player: probe.Maintenance, action: str, parent: Path, folder: Path,
                    *, status: str, source_bytes: int, items: int,
                    unmatched_rows: list[tuple[int, str, str]], offline: int = 0, duplicates: int = 0) -> None:
    expected = (
        f"iris-next: inspection action={action} status={status} source_bytes={source_bytes} "
        f"items={items} unmatched={len(unmatched_rows)} offline={offline} duplicates={duplicates}\n"
    )
    for row_num, reason, next_step in unmatched_rows:
        expected += f"iris-next: unmatched row={row_num} reason={reason} next={next_step}\n"
    actual = _run_explain(player, action, parent, folder)
    probe.require(actual == expected.encode("utf-8"),
                  f"{action} --explain mismatch:\nexpected={expected!r}\nactual={actual.decode('utf-8', 'replace')!r}")


def _write_legacy_dir(folder: Path, annotations: dict, folder_skips: dict) -> dict[str, str]:
    folder.mkdir(parents=True, mode=0o700)
    for lock in (".iris-instance.lock", ".iris-profile-restore.lock", "annotations.lock", "folder-skips.lock"):
        probe.create(folder / lock)
    probe.create(folder / "annotations.json", run.encode(annotations))
    probe.create(folder / "folder-skips.json", run.encode(folder_skips))
    return sha256_tree(folder)


def verify_corpus_explanations(player: probe.Maintenance, root: Path) -> None:
    """Verify the generated run.py corpus directly against the real iris importer."""
    # Place corpus directly at root / "s" (matching test_run.py's MAX_PATH budget).
    corpus_dir = root / "s"
    run.run("create", corpus_dir)
    before_corpus = sha256_tree(corpus_dir)

    parent = player.case / "pc"
    parent.mkdir(mode=0o700)
    player.initialize(parent)
    base_p = corpus_dir / "base" / "p"
    ann_bytes = (base_p / "annotations.json").stat().st_size
    skip_bytes = (base_p / "folder-skips.json").stat().st_size

    # The pinned synthetic corpus predates the records/queue lock requirement.
    # Keep its digest unchanged and use independent, locked copies for the
    # importer. Never manufacture missing locks inside the selected source.
    history = player.case / "hc"
    history.mkdir(mode=0o700)
    for lock in (".iris-instance.lock", ".iris-profile-restore.lock", "records.lock", "queue.lock"):
        probe.create(history / lock)
    for name in ("records.tsv", "recent.tsv", "queue.json"):
        probe.create(history / name, (base_p / name).read_bytes())
    for action, name, count in (
        ("import-favorites", "records.tsv", 1),
        ("import-progress", "records.tsv", 1),
        ("import-recent", "recent.tsv", 1),
        ("import-queue", "queue.json", 2),
    ):
        _expect_explain(player, action, parent, history, status="conflict",
                        source_bytes=(base_p / name).stat().st_size, items=count,
                        unmatched_rows=[(n + 1, "non-local", "keep-original") for n in range(count)])
        player.deny(action, "unmatched", parent=parent, folder=history)
    (history / "records.tsv").write_bytes((corpus_dir / "cases" / "x" / "records.tsv").read_bytes())
    for action in ("import-favorites", "import-progress"):
        player.deny(action, "legacy", parent=parent, folder=history)

    if os.name == "nt":
        unmatched_ann = [(i, "unsupported", "keep-original") for i in (1, 2, 3)]
    else:
        unmatched_ann = [(i, "not-indexed", "gallery-add-folder") for i in (1, 2, 3)]
    _expect_explain(player, "import-annotations", parent, base_p,
                    status="conflict", source_bytes=ann_bytes, items=3, unmatched_rows=unmatched_ann)
    player.deny("import-annotations", "unmatched", parent=parent, folder=base_p)

    if os.name == "nt":
        player.deny("import-folder-skips", "legacy", explain=True, parent=parent, folder=base_p)
    else:
        unmatched_skips = [(1, "not-indexed", "gallery-add-folder"), (2, "not-indexed", "gallery-add-folder")]
        _expect_explain(player, "import-folder-skips", parent, base_p,
                        status="conflict", source_bytes=skip_bytes, items=2, unmatched_rows=unmatched_skips)
        player.deny("import-folder-skips", "unmatched", parent=parent, folder=base_p)

    # Unattributable remote URI case (m) reports row 4 as non-local.
    case_m = corpus_dir / "cases" / "m"
    m_bytes = (case_m / "annotations.json").stat().st_size
    _expect_explain(player, "import-annotations", parent, case_m,
                    status="conflict", source_bytes=m_bytes, items=4,
                    unmatched_rows=[*unmatched_ann, (4, "non-local", "keep-original")])
    player.deny("import-annotations", "unmatched", parent=parent, folder=case_m)

    # Corrupted / unknown version / pending journal cases reject cleanly.
    player.deny("import-annotations", "legacy", explain=True, parent=parent, folder=corpus_dir / "cases" / "a")
    player.deny("import-folder-skips", "legacy", explain=True, parent=parent, folder=corpus_dir / "cases" / "f")
    for journal_case in ("r", "p"):
        player.deny("import-annotations", "unfinished", explain=True,
                    parent=parent, folder=corpus_dir / "cases" / journal_case)
        player.deny("import-folder-skips", "unfinished", explain=True,
                    parent=parent, folder=corpus_dir / "cases" / journal_case)

    run.run("verify", corpus_dir)
    probe.require(sha256_tree(corpus_dir) == before_corpus, "corpus bytes or SHA-256 changed after inspection")


def verify_history(player: probe.Maintenance, parent: Path, clip_a: Path, clip_b: Path) -> None:
    """Check the old 16 big-endian words against the native little-endian progress payload."""
    folder = player.case / "h"
    folder.mkdir(mode=0o700)
    for name in (".iris-instance.lock", ".iris-profile-restore.lock", "records.lock"):
        probe.create(folder / name)
    a, b = (frozen_local_uri(path).encode().hex() for path in (clip_a, clip_b))
    words = (3, *([0] * 14), 1 << 63)
    bits = struct.pack(">16Q", *words).hex()
    records = f"{b}\t1\t0.000\t0.000\n{a}\t0\t42.501\t120.009\twatched={bits}\n".encode()
    recent = f"{b}\t{'片段 B'.encode().hex()}\n{a}\n".encode()
    probe.create(folder / "records.tsv", records)
    probe.create(folder / "recent.tsv", recent)
    before = sha256_tree(folder)
    root = parent / "iris-next"
    profile, revision, baseline = read_db(root)
    for action, data, count in (("import-progress", records, 1), ("import-recent", recent, 2)):
        args = player.args(action, parent=parent, folder=folder)
        fields = dict(status="ready", source_bytes=len(data), items=count, unmatched=0, offline=0, duplicates=0)
        _expect_explain(player, action, parent, folder, status="ready", source_bytes=len(data),
                        items=count, unmatched_rows=[])
        probe.review(player, args, action, fields, decision="cancel")
        probe.review(player, args, action, fields, completed=dict(outcome="imported"), watch=(folder,))
        player.reopen(parent=parent)
        probe.review(player, args, action, dict(fields, status="already-matches"),
                     completed=dict(outcome="already-matches"), watch=(folder,))
    _, after, contents = read_db(root)
    probe.require(after == revision + 2 and all(contents.get(k) == v for k, v in baseline.items()),
                  "history import replayed a write or changed unrelated data")
    checkpoints = {k: value for (col, k), (_, value) in contents.items()
                   if col == COLLECTION_PROGRESS and k.startswith("progress/")}
    expected = struct.pack("<BQIQI16Q", 1, 42, 501_000_000, 120, 9_000_000, *words)
    probe.require(checkpoints == {f"progress/{profile}/1/1": expected}, "progress position or bin order changed")
    lists = [json.loads(value)["document"]["List"] for (col, k), (_, value) in contents.items()
             if col == COLLECTION_QUEUE and k.startswith("playlist/")]
    probe.require(len(lists) == 1 and lists[0]["name"] == "Iris 0.0.67 · 最近打开"
                  and lists[0]["checkpoint"] is None
                  and [(r["content"], r["title"]) for r in lists[0]["rows"]] == [(3, "片段 B"), (1, None)]
                  and not any(k.startswith("recent/") for col, k in contents if col == COLLECTION_QUEUE),
                  "recent media were reordered, renamed or automatically selected")
    probe.require(sha256_tree(folder) == before, "history originals changed")


def verify_note_links(player: probe.Maintenance, unique: Path, ambiguous: Path, clip: Path) -> None:
    """a0453e73 uses SHA256(uri) for the file and SHA256(asset_dir || uri) inside it."""
    old = player.case / "n"
    notes = old / "notes"
    uri = frozen_local_uri(clip).encode()
    stem = sha256(uri).hexdigest()
    assets = notes / "media.attachments" / sha256(stem.encode()).hexdigest()
    assets.mkdir(mode=0o700, parents=True)
    for lock in (old / ".iris-instance.lock", old / ".iris-profile-restore.lock",
                 notes / (stem + ".lock"), assets / ".lock"):
        probe.create(lock)
    probe.create(assets / (probe.FRAME_DIGEST + ".jpg"), probe.FRAME)
    token = sha256(str(assets).encode() + uri).hexdigest()
    literal = f"\r\n`[原样](#t=2&media={token})`\r\n![帧](attachment:{probe.FRAME_DIGEST})\r\n"

    def body(digest: str) -> bytes:
        return (f"# 原稿\r\n> 字幕与转写摘录\r\n[定位](#t=1234&media={digest})" + literal).encode()

    original = body(token)
    probe.create(notes / (stem + ".md"), original)
    source = sha256_tree(old)
    size = len(original) + len(probe.FRAME)
    for parent, media, markdown in ((unique, [1, 1], body(sha256(clip.read_bytes()).hexdigest())),
                                    (ambiguous, None, original)):
        profile = parent / "iris-next"
        identity, before, previous = read_db(profile)
        args = player.args("import-note", parent=parent, folder=old, stem=stem)
        fields = dict(status="ready", source_bytes=size, write_bytes=size, issues=0,
                      missing_frames=0, damaged_frames=0, unmatched="true" if media is None else "false")
        probe.review(player, args, "import-note", fields, decision="cancel")
        probe.review(player, args, "import-note", fields, completed=dict(outcome="imported"), watch=(old,))
        player.reopen(parent=parent)
        key = sha256(b"iris legacy note" + identity.to_bytes(8, "big") + stem.encode()).hexdigest()[:32]
        digest = sha256(markdown).hexdigest()
        owner = list(bytes.fromhex(key))
        card = dict(profile=identity, id=owner, assets=owner, conflict_of=None, media=media, legacy_digest=stem)
        _, after, records = read_db(profile)
        revision, raw = records.pop((COLLECTION_NOTES, key))
        probe.require(revision == after == before + 1 and records == previous,
                      "note import wrote an unrelated record or duplicated an earlier note")
        probe.require(restart.parse_evidence_json(raw) == dict(card=card, digest=digest),
                      "a selected note was associated with the wrong indexed revision")
        probe.check_originals(profile / "works", {
            f"{key}-{digest}.md": markdown,
            f"{key}-{probe.FRAME_DIGEST}.jpg": probe.FRAME,
        })
        snapshot = probe.snapshot(profile)
        probe.review(player, args, "import-note", dict(fields, status="already-matches", write_bytes=0),
                     completed=dict(outcome="already-matches"), watch=(old,))
        probe.require(probe.snapshot(profile) == snapshot, "retry changed a reviewed media note")
        probe.require(sha256_tree(old) == source, "media note import changed its legacy originals")


def verify_end_to_end_import(player: probe.Maintenance, work: Path) -> None:
    """Verify full positive import, object disambiguation, out-of-range marker retention,
    idempotency, target conflict safety, unattributable/ambiguous rejection, and byte-identical originals.
    """
    media = work / "media"
    dir_a = media / "A"
    dir_b = media / "B"
    dir_sub = dir_a / "sub"
    for folder in (dir_a, dir_b, dir_sub):
        folder.mkdir(parents=True, mode=0o700)

    clip_a = dir_a / "clip.mp4"
    photo_a = dir_a / "photo.jpg"
    clip_b = dir_b / "clip.mp4"
    sub_clip = dir_sub / "clip.mp4"
    clip_a_bytes = b"synthetic clip A payload - 120s cut"
    photo_a_bytes = probe.FRAME
    clip_b_bytes = b"synthetic clip B payload - distinct directory same filename"
    sub_clip_bytes = b"synthetic nested subdirectory clip"
    for path, content in ((clip_a, clip_a_bytes), (photo_a, photo_a_bytes),
                          (clip_b, clip_b_bytes), (sub_clip, sub_clip_bytes)):
        probe.create(path, content)
    before_media_sha = sha256_tree(media)

    annotations, folder_skips = run.metadata_payload(
        str(dir_a),
        str(dir_b),
        uri_a_clip=frozen_local_uri(clip_a),
        uri_a_photo=frozen_local_uri(photo_a),
        uri_b_clip=frozen_local_uri(clip_b),
    )
    legacy_base = work / "legacy_base"
    before_legacy_sha = _write_legacy_dir(legacy_base, annotations, folder_skips)
    ann_len = (legacy_base / "annotations.json").stat().st_size
    skip_len = (legacy_base / "folder-skips.json").stat().st_size

    # Profile 1: indexed library with A/clip.mp4 (id=1), A/photo.jpg (id=2), B/clip.mp4 (id=3).
    parent1 = work / "p_main"
    parent1.mkdir(mode=0o700)
    profile1_id = player.initialize(parent1)
    profile1_root = parent1 / "iris-next"
    digest_a_clip = sha256(clip_a_bytes).digest()
    digest_a_photo = sha256(photo_a_bytes).digest()
    digest_b_clip = sha256(clip_b_bytes).digest()
    seed_library_entries(profile1_root, profile1_id, [
        dict(path=clip_a, digest=digest_a_clip, available=True),
        dict(path=photo_a, digest=digest_a_photo, available=True),
        dict(path=clip_b, digest=digest_b_clip, available=True),
    ])
    player.reopen(parent=parent1)

    # 1. Preview & cancel annotations -> zero DB write or stray files in parent1.
    ann_ready = dict(status="ready", source_bytes=ann_len, items=3, unmatched=0, offline=0, duplicates=0)
    _expect_explain(player, "import-annotations", parent1, legacy_base,
                    status="ready", source_bytes=ann_len, items=3, unmatched_rows=[])
    probe.review(player, player.args("import-annotations", parent=parent1, folder=legacy_base),
                 "import-annotations", ann_ready, decision="cancel", watch=(parent1, legacy_base, media))
    _, rev_after_cancel, _ = read_db(profile1_root)
    probe.require(rev_after_cancel == 1, "cancelled annotation import changed DB revision")

    # 2. Confirm annotations import -> verify exact imported content & object relationships.
    probe.review(player, player.args("import-annotations", parent=parent1, folder=legacy_base),
                 "import-annotations", ann_ready, completed=dict(outcome="imported"), watch=(legacy_base, media))
    player.reopen(parent=parent1)
    _, rev_after_ann, records = read_db(profile1_root)
    probe.require(rev_after_ann == 2, f"expected DB revision 2 after annotations import, got {rev_after_ann}")

    photo_mark_rows = {k: json.loads(v.decode("utf-8"))
                       for (c, k), (_, v) in records.items() if c == COLLECTION_PHOTO_MARKS}
    probe.require(photo_mark_rows == {
        "1.1": dict(rating=4, color="green", rejected=False, versions=[0, 0, 0]),
        "2.1": dict(rating=5, color="purple", rejected=True, versions=[0, 0, 0]),
        "3.1": dict(rating=1, color="red", rejected=True, versions=[0, 0, 0]),
    }, f"unexpected PhotoMarks rows: {photo_mark_rows!r}")

    marker_rows = {k: v for (c, k), (_, v) in records.items() if c == COLLECTION_TIME_MARKERS}
    expected_marker_key = f"markers/{profile1_id}/1/1"
    probe.require(list(marker_rows) == [expected_marker_key],
                  f"expected markers only on A/clip.mp4 ({expected_marker_key}), got {list(marker_rows)!r}")
    bound_digest, decoded_markers = decode_time_markers(marker_rows[expected_marker_key])
    probe.require(bound_digest == digest_a_clip.hex() and bound_digest != digest_b_clip.hex(),
                  "markers bound to wrong content digest")
    probe.require(decoded_markers == [
        dict(id="east", position_ms=run.SAME_INSTANT_MS, label="east", color="blue"),
        dict(id="west", position_ms=run.SAME_INSTANT_MS, label="west", color="orange"),
        dict(id="beyond", position_ms=run.OUT_OF_RANGE_MS, label="beyond duration", color=""),
    ], f"unexpected imported time markers: {decoded_markers!r}")

    # 3. Confirm folder-skips import -> verify exact parent directory rules and no child leak.
    skip_ready = dict(status="ready", source_bytes=skip_len, items=2, unmatched=0, offline=0, duplicates=0)
    _expect_explain(player, "import-folder-skips", parent1, legacy_base,
                    status="ready", source_bytes=skip_len, items=2, unmatched_rows=[])
    probe.review(player, player.args("import-folder-skips", parent=parent1, folder=legacy_base),
                 "import-folder-skips", skip_ready, completed=dict(outcome="imported"), watch=(legacy_base, media))
    player.reopen(parent=parent1)
    _, rev_after_skips, records_imported = read_db(profile1_root)
    probe.require(rev_after_skips == 3, f"expected DB revision 3 after folder-skips import, got {rev_after_skips}")

    id_a = directory_id(profile1_id, dir_a)
    id_b = directory_id(profile1_id, dir_b)
    id_sub = directory_id(profile1_id, dir_sub)
    progress_rows = {k: v for (c, k), (_, v) in records_imported.items() if c == COLLECTION_PROGRESS}
    key_a = f"folder-skip/v1/{id_a.hex()}"
    key_b = f"folder-skip/v1/{id_b.hex()}"
    key_sub = f"folder-skip/v1/{id_sub.hex()}"
    probe.require(set(progress_rows) == {key_a, key_b} and key_sub not in progress_rows,
                  f"unexpected folder-skip keys: {sorted(progress_rows)!r}")
    probe.require(decode_folder_skip(id_a, progress_rows[key_a]) == (8, 35), "folder A skip mismatch")
    probe.require(decode_folder_skip(id_b, progress_rows[key_b]) == (15, 12), "folder B skip mismatch")

    # 4. Re-import idempotency: already-matches, zero revision bump, zero duplicate inflation.
    _expect_explain(player, "import-annotations", parent1, legacy_base,
                    status="already-matches", source_bytes=ann_len, items=3, unmatched_rows=[])
    probe.review(player, player.args("import-annotations", parent=parent1, folder=legacy_base),
                 "import-annotations", dict(ann_ready, status="already-matches"),
                 completed=dict(outcome="already-matches"), watch=(legacy_base, media))
    _expect_explain(player, "import-folder-skips", parent1, legacy_base,
                    status="already-matches", source_bytes=skip_len, items=2, unmatched_rows=[])
    probe.review(player, player.args("import-folder-skips", parent=parent1, folder=legacy_base),
                 "import-folder-skips", dict(skip_ready, status="already-matches"),
                 completed=dict(outcome="already-matches"), watch=(legacy_base, media))
    _, rev_after_repeat, records_after_repeat = read_db(profile1_root)
    probe.require(rev_after_repeat == rev_after_skips and records_after_repeat == records_imported,
                  "re-import mutated database or inflated records")

    # 5. Target conflict preserves existing PhotoMarks, TimeMarkers, and FolderSkips safely.
    edited_marks_ann = json.loads(run.encode(annotations))
    edited_marks_ann[frozen_local_uri(clip_a)]["rating"] = 5
    edited_skips = json.loads(run.encode(folder_skips))
    edited_skips["folders"][str(dir_a)]["intro_seconds"] = 20
    legacy_conflict = work / "legacy_conflict"
    before_conflict_sha = _write_legacy_dir(legacy_conflict, edited_marks_ann, edited_skips)
    _expect_explain(player, "import-annotations", parent1, legacy_conflict,
                    status="conflict", source_bytes=(legacy_conflict / "annotations.json").stat().st_size,
                    items=3, unmatched_rows=[])
    player.deny("import-annotations", "conflict", parent=parent1, folder=legacy_conflict)
    _expect_explain(player, "import-folder-skips", parent1, legacy_conflict,
                    status="conflict", source_bytes=(legacy_conflict / "folder-skips.json").stat().st_size,
                    items=2, unmatched_rows=[])
    player.deny("import-folder-skips", "conflict", parent=parent1, folder=legacy_conflict)
    probe.require(sha256_tree(legacy_conflict) == before_conflict_sha, "conflict check altered legacy_conflict")

    edited_markers_ann = json.loads(run.encode(annotations))
    edited_markers_ann[frozen_local_uri(clip_a)]["markers"]["east"]["label"] = "edited"
    legacy_marker_conflict = work / "legacy_marker_conflict"
    before_mconflict_sha = _write_legacy_dir(legacy_marker_conflict, edited_markers_ann, folder_skips)
    _expect_explain(player, "import-annotations", parent1, legacy_marker_conflict,
                    status="conflict", source_bytes=(legacy_marker_conflict / "annotations.json").stat().st_size,
                    items=3, unmatched_rows=[])
    player.deny("import-annotations", "conflict", parent=parent1, folder=legacy_marker_conflict)
    probe.require(sha256_tree(legacy_marker_conflict) == before_mconflict_sha,
                  "marker conflict check altered legacy_marker_conflict")

    _, rev_after_conflict, records_after_conflict = read_db(profile1_root)
    probe.require(rev_after_conflict == rev_after_skips and records_after_conflict == records_imported,
                  "target conflict overwrote existing work")

    # 6. Unattributable entries block partial import cleanly on a fresh profile & retain originals.
    parent2 = work / "p_unattributable"
    parent2.mkdir(mode=0o700)
    profile2_id = player.initialize(parent2)
    profile2_root = parent2 / "iris-next"
    seed_library_entries(profile2_root, profile2_id, [
        dict(path=clip_a, digest=digest_a_clip, available=True),
        dict(path=photo_a, digest=digest_a_photo, available=True),
        dict(path=clip_b, digest=digest_b_clip, available=True),
    ])
    player.reopen(parent=parent2)

    mixed_ann = json.loads(run.encode(annotations))
    mixed_ann[run.CLIPS[0][0]] = dict(rating=3, color="yellow", rejected=False, markers={})
    mixed_skips = json.loads(run.encode(folder_skips))
    unindexed_dir = str(media / "C_unindexed")
    mixed_skips["folders"][unindexed_dir] = dict(intro_seconds=5, outro_seconds=9)
    legacy_unattr = work / "legacy_unattributable"
    before_unattr_sha = _write_legacy_dir(legacy_unattr, mixed_ann, mixed_skips)

    non_local_row = sorted(mixed_ann).index(run.CLIPS[0][0]) + 1
    _expect_explain(player, "import-annotations", parent2, legacy_unattr,
                    status="conflict", source_bytes=(legacy_unattr / "annotations.json").stat().st_size,
                    items=4, unmatched_rows=[(non_local_row, "non-local", "keep-original")])
    player.deny("import-annotations", "unmatched", parent=parent2, folder=legacy_unattr)

    unindexed_row = sorted(mixed_skips["folders"]).index(unindexed_dir) + 1
    _expect_explain(player, "import-folder-skips", parent2, legacy_unattr,
                    status="conflict", source_bytes=(legacy_unattr / "folder-skips.json").stat().st_size,
                    items=3, unmatched_rows=[(unindexed_row, "not-indexed", "gallery-add-folder")])
    player.deny("import-folder-skips", "unmatched", parent=parent2, folder=legacy_unattr)

    _, rev2, records2 = read_db(profile2_root)
    probe.require(rev2 == 1 and all(c == COLLECTION_LIBRARY for c, _ in records2),
                  "unattributable entry partially published records")
    probe.require(sha256_tree(legacy_unattr) == before_unattr_sha, "unattributable rejection altered originals")

    # 7. Ambiguous path (disconnected older cut + live cut at same path) blocks import cleanly.
    parent3 = work / "p_ambiguous"
    parent3.mkdir(mode=0o700)
    profile3_id = player.initialize(parent3)
    profile3_root = parent3 / "iris-next"
    old_cut_digest = sha256(b"older replaced cut of A/clip.mp4").digest()
    seed_library_entries(profile3_root, profile3_id, [
        dict(path=clip_a, digest=old_cut_digest, available=False),
        dict(path=photo_a, digest=digest_a_photo, available=True),
        dict(path=clip_b, digest=digest_b_clip, available=True),
        dict(path=clip_a, digest=digest_a_clip, available=True),
    ])
    player.reopen(parent=parent3)

    ambiguous_row = sorted(annotations).index(frozen_local_uri(clip_a)) + 1
    _expect_explain(player, "import-annotations", parent3, legacy_base,
                    status="conflict", source_bytes=ann_len, items=3,
                    unmatched_rows=[(ambiguous_row, "ambiguous", "review-library")])
    player.deny("import-annotations", "unmatched", parent=parent3, folder=legacy_base)
    _, rev3, records3 = read_db(profile3_root)
    probe.require(rev3 == 1 and all(c == COLLECTION_LIBRARY for c, _ in records3),
                  "ambiguous entry partially published records")

    verify_history(player, parent1, clip_a, clip_b)
    verify_note_links(player, parent1, parent3, clip_a)
    # 8. Final byte-identical SHA-256 verification for all legacy originals and media files.
    probe.require(sha256_tree(legacy_base) == before_legacy_sha, "legacy_base originals changed during import")
    probe.require(sha256_tree(media) == before_media_sha, "media originals changed during import")
    for parent in (parent1, parent2, parent3):
        player.reopen(parent=parent)


def verify(binary: Path, mpv_lib_dir: Path | None = None) -> dict:
    binary = binary.resolve(strict=True)
    # Empty temp prefix + root / "s" preserves test_run.py's Windows MAX_PATH <= 260 budget.
    with tempfile.TemporaryDirectory(prefix="") as tmp:
        root = Path(tmp).resolve(strict=True)
        env = restart.environment("windows" if os.name == "nt" else "profile", root, os.environ)
        if sys.platform.startswith("linux"):
            env = restart.linux_player_environment(binary, env, mpv_lib_dir)
        player = probe.Maintenance(binary, root, env)
        denial = player.run("--probe-video", rejected=True)
        probe.require(b"usage: iris " in denial, "ordinary iris binary without devtools is required")
        verify_corpus_explanations(player, root)
        verify_end_to_end_import(player, player.case)
        probe.require(not list(root.glob("iris-next-dev-*")), "temporary startup scope leaked")
    return dict(
        verified=True,
        annotations_items=3,
        markers=3,
        same_instant_ms=run.SAME_INSTANT_MS,
        out_of_range_ms=run.OUT_OF_RANGE_MS,
        folder_skips=2,
        checks=[
            "corpus-explain-and-mutations",
            "preview-cancel-and-import",
            "same-filename-disambiguation",
            "same-instant-and-out-of-range-markers",
            "folder-skips-parent-only",
            "idempotent-reimport",
            "target-conflict-protection",
            "unattributable-and-ambiguous-rejection",
            "byte-identical-originals-sha256",
            "progress-and-watched-intervals",
            "independent-recent-playlist",
            "legacy-note-link-binding-and-ambiguity",
        ],
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--ordinary-bin", type=Path, required=True, help="ordinary Iris Next binary (no devtools)")
    parser.add_argument("--mpv-lib-dir", type=Path, help="explicit Linux development library directory")
    args = parser.parse_args()
    summary = verify(args.ordinary_bin, args.mpv_lib_dir)
    print(json.dumps(summary, sort_keys=True))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, RuntimeError, sqlite3.Error, subprocess.SubprocessError) as error:
        reason = error if isinstance(error, RuntimeError) else type(error).__name__
        print(f"legacy-profile verify-import failed: {reason}", file=sys.stderr)
        sys.exit(1)
