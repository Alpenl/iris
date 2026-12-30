"""Read only a prepared M0-1d local-video exercise copy. See docs/DEVELOPMENT.md.

This inspects selected bytes and relationships. It cannot establish which
binary produced them, verify an installation, or certify a reference run.
The synthetic inventory has a separate verifier in run.py.
"""
import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import re
import stat
import sys
import unicodedata
from urllib.parse import quote, unquote

import run


# Frozen 0.0.67 settings, keymap, store, iris-api/panel, backup and playlist limits.
PROFILE = {"settings.conf": 2 << 20, "keymap.json": 256 << 10, "records.tsv": 16 << 20,
           "annotations.json": 16 << 20, "folder-skips.json": 1 << 20,
           "recent.tsv": 4 << 20, "queue.json": 8 << 20, "notes/notes.md": 256 << 10}
MODES = ("normal", "portable_data")
FILES = {f"{mode}/{name}": size for mode in MODES for name, size in PROFILE.items()}
FILES.update({"backup.json": 2 << 20, "list.m3u8": 8 << 20})
parse_json = run.legacy_snapshot.parse_evidence_json


class Rejected(ValueError):
    """Only fixed labels, never exception text from a path or a parser."""


def check(condition, label):
    if not condition:
        raise Rejected(label)


def stamp(info):
    check(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and not run.redirected(info), "linked input")
    # On Windows 3.12 lstat and fstat can disagree on the meaning of ctime.
    changed = info.st_ctime_ns if os.name != "nt" else None
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, changed


def absent(path, label):
    try:
        path.lstat()
    except FileNotFoundError:
        return
    raise Rejected(label)


def inventory(root):
    # Never list a directory, follow paths from the documents or look for a user profile.
    check(not root.drive.startswith("\\\\"), "local copy required")
    run.check_parents(root)
    run.directory(root)
    absent(root / run.INVENTORY, "keep synthetic fixtures separate")
    for mode in MODES:
        run.directory(root / mode)
        run.directory(root / mode / "notes")
        for marker in (".iris-profile-restore", ".iris-portable-import"):
            absent(root / mode / marker, "unfinished transaction")
    return {name: stamp((root / name).lstat()) for name in FILES}


def read_copy(root):
    before = inventory(root)
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0) | getattr(os, "O_BINARY", 0)
    data = {}
    for name, limit in FILES.items():
        path = root / name
        run.check_parents(path)
        expected = before[name]
        check(0 < expected[2] <= limit and stamp(path.lstat()) == expected, name)
        with os.fdopen(os.open(path, flags), "rb") as stream:
            check(stamp(os.fstat(stream.fileno())) == expected, name)
            raw = stream.read(expected[2] + 1)
            check(len(raw) == expected[2] and stamp(os.fstat(stream.fileno())) == expected, name)
        data[name] = raw
    check(before == inventory(root), "changed copy")
    return data


def local_path(uri, platform):
    # media_uri.rs::fast_local_file_uri. Work on strings on either host.
    check(isinstance(uri, str) and uri.startswith("file:///") and len(uri) <= 8192, "local URI")
    path = unquote(uri[8:], errors="strict")
    check(all(part not in ("", ".", "..") for part in path.split("/"))
          and "\\" not in path and path.isprintable()
          and quote(path, safe="/!$&'()*+,-.:;=@[]_~|") == uri[8:], "local URI")
    drive = re.match("[A-Z]:/", path)
    if platform == "windows":
        check(drive and ":" not in path[2:], "Windows local URI")
        return path.replace("/", "\\")
    check(not drive, "macOS local URI")
    return "/" + path


def hex_text(value, limit):
    check(0 < len(value) <= limit * 2 and re.fullmatch("[a-f0-9]+", value), "hex field")
    return bytes.fromhex(value).decode()


def rows(text, limit):
    check(text.endswith("\n") and text.count("\n") <= limit, "incomplete or excessive TSV rows")
    for line in text[:-1].split("\n"):
        yield line.split("\t", 5)


def playback(records, recent, platform):
    # Fresh store.rs and store/recent.rs writes, including the 1024-bin coverage bitmap.
    favorites, progress, saved, recents = set(), set(), set(), set()
    durations = {}
    for fields in rows(records, 4096):
        key, favorite, position, duration, *tail = fields
        uri = hex_text(key, 128 << 10)
        local_path(uri, platform)
        check(uri not in saved and favorite in ("0", "1"), "records.tsv")
        saved.add(uri)
        for value in (position, duration):
            check(re.fullmatch(r"(?:0|[1-9][0-9]{0,308})\.[0-9]{3}", value)
                  and float(value) < float("inf"), "progress")
        whole, frac = duration.split(".")
        durations[uri] = int(whole) * 1000 + int(frac)
        if tail:
            check(len(tail) == 1 and re.fullmatch("watched=[0-9a-f]{256}", tail[0])
                  and tail[0] != "watched=" + "0" * 256 and float(duration) > 0, "watched")
        if favorite == "1":
            favorites.add(uri)
        if 0 < float(position) < float(duration):
            progress.add(uri)
    for fields in rows(recent, 20):
        key, *title = fields
        uri = hex_text(key, 128 << 10)
        local_path(uri, platform)
        check(uri not in recents and (not title or len(title) == 1 and hex_text(title[0], 256).isprintable()),
              "recent.tsv")
        recents.add(uri)
    counts = dict(favorites=len(favorites), recent=len(recents), progress=len(progress))
    return counts, favorites & recents & progress, durations


def queue_export(queue, platform):
    # playlist.rs::serialize_m3u8 writes native absolute paths for this
    # exercise, with the playlist in a separate directory from the clips.
    check(isinstance(queue, dict) and queue.keys() == {"version", "order", "items"}
          and type(queue["version"]) is int and queue["version"] == 1
          and queue["order"] in ("sequential", "repeat_all", "shuffle")
          and isinstance(queue["items"], list) and 0 < len(queue["items"]) <= 10000, "queue.json")
    clips, lines = set(), ["#EXTM3U\n"]
    for item in queue["items"]:
        check(isinstance(item, dict) and item.keys() == {"uri", "title", "kind"}
              and item["kind"] == "video", "video item")
        title = item["title"]
        path = local_path(item["uri"], platform)
        check(isinstance(title, str) and title.strip() == title and title.isprintable()
              and 0 < len(title.encode()) <= 256, "video title")
        # store/queue.rs::filter_persistable_items receives unique live rows.
        check(item["uri"] not in clips, "duplicate queue identity")
        clips.add(item["uri"])
        lines.append(f"#EXTINF:-1,{title}\n{path}\n")
    return clips, "".join(lines).encode()


def _disallowed_marker_char(ch):
    code = ord(ch)
    if ch in ("\t", "\n"):
        return False
    if unicodedata.category(ch) == "Cc" or code in (0x061C, 0x2028, 0x2029, 0xFEFF):
        return True
    return (0x200E <= code <= 0x200F) or (0x202A <= code <= 0x202E) or (0x2066 <= code <= 0x2069)


def metadata(annotations, skips, clips, platform, durations=None):
    """Check the requested two-clip exercise, without opening any media paths."""
    colors = ("red", "orange", "yellow", "green", "blue", "purple", "gray")
    durations = durations or {}
    check(isinstance(annotations, dict) and 2 <= len(annotations) <= 4096
          and annotations.keys() <= clips, "annotated queue items")
    check(isinstance(skips, dict) and skips.keys() == {"version", "folders"}
          and type(skips["version"]) is int and skips["version"] == 1
          and isinstance(skips["folders"], dict), "folder-skips.json")
    folders = skips["folders"]
    names, parents, values, ratings = set(), set(), set(), set()
    count = rejected = out_of_range = 0
    together = False
    for uri, marks in annotations.items():
        folder, name = local_path(uri, platform).rsplit("\\" if platform == "windows" else "/", 1)
        names.add(name)
        parents.add(folder)
        check(isinstance(marks, dict) and marks.keys() == {"rating", "color", "rejected", "markers"}
              and type(marks["rating"]) is int and 1 <= marks["rating"] <= 5
              and marks["color"] in colors and type(marks["rejected"]) is bool
              and isinstance(marks["markers"], dict) and len(marks["markers"]) <= 1000, "annotations.json")
        ratings.add(marks["rating"])
        rejected += marks["rejected"]
        positions = set()
        duration_ms = durations.get(uri)
        for key, point in marks["markers"].items():
            check(isinstance(key, str) and re.fullmatch(r"[A-Za-z0-9._-]{1,256}", key)
                  and isinstance(point, dict) and point.keys() == {"id", "position_ms", "label", "color"}
                  and point["id"] == key and isinstance(point["label"], str)
                  and len(point["label"].encode()) <= 256
                  and not any(_disallowed_marker_char(ch) for ch in point["label"])
                  and point["color"] in (*colors, None), "marker")
            time = point["position_ms"]
            check(isinstance(time, str) and re.fullmatch(r"0|[1-9][0-9]{0,19}", time)
                  and int(time) < 2 ** 64, "marker position")
            if duration_ms is not None and int(time) > duration_ms:
                out_of_range += 1
            count += 1
            together |= time in positions
            positions.add(time)
    check(len(names) == 1 and len(parents) == len(annotations) and together and count <= 10000
          and len(ratings) >= 2 and 0 < rejected < len(annotations), "same name and instant")
    check(parents == folders.keys(), "folder relations")
    for rule in folders.values():
        check(isinstance(rule, dict) and rule.keys() == {"intro_seconds", "outro_seconds"}
              and all(type(v) is int and 1 <= v <= 65535 for v in rule.values()), "folder bounds")
        values.add((rule["intro_seconds"], rule["outro_seconds"]))
    check(len(values) >= 2, "distinct folder skips")
    return dict(annotations=len(annotations), markers=count, out_of_range_markers=out_of_range,
                folder_skips=len(folders), rejected=rejected)


def profile(data, mode, platform, baseline):
    def read(name):
        return data[f"{mode}/{name}"].decode()

    settings = read("settings.conf")
    names = {key for group in baseline["settings"].values() for key in group}
    values = {}
    check(settings.endswith("\n"), "settings.conf")
    for line in settings[:-1].split("\n"):
        key, separator, value = line.partition(" = ")
        check(separator and key in names and key not in values, "settings.conf")
        values[key] = value
    step = values.get("seek_step", "")
    check(re.fullmatch(r"[1-9][0-9]?(?:\.[0-9]{1,2})?", step) and 1 <= float(step) <= 60, "seek step")
    keys = parse_json(read("keymap.json"))
    actions = {key for group in baseline["actions"].values() for key in group}
    check(isinstance(keys, dict) and keys.keys() == {"scheme", "overrides", "extra_bindings"}
          and keys["scheme"] in ("iris_default", "mpv_classic", "pot_player", "iina"), "keymap.json")
    primary, extra = keys["overrides"], keys["extra_bindings"]
    check(isinstance(primary, dict) and primary and isinstance(extra, dict) and extra
          and primary.keys() | extra.keys() <= actions, "keymap actions")
    for action in primary.keys() | extra.keys():
        others = extra.get(action, [])
        check(isinstance(others, list) and (action not in extra or 1 <= len(others) <= 3), "extra bindings")
        chords = ([primary[action]] if action in primary else []) + others
        check(all(isinstance(c, str) and c.strip() and c.isprintable() for c in chords)
              and len(set(chords)) == len(chords), "keymap chords")
    counts, linked, durations = playback(read("records.tsv"), read("recent.tsv"), platform)
    queue = parse_json(read("queue.json"))
    clips, playlist = queue_export(queue, platform)
    counts.update(metadata(parse_json(read("annotations.json")), parse_json(read("folder-skips.json")),
                           clips, platform, durations))
    linked &= clips
    check(linked and read("notes/notes.md").strip(), "no linked progress favorite or general note")
    counts.update(linked_progress_favorites=len(linked), queue=len(queue["items"]), general_notes=1,
                  primary_overrides=len(primary), extra_bindings=sum(map(len, extra.values())))
    return counts, linked, float(step), playlist


def inspect(root, platform, against=None):
    baseline, pins = run.legacy_snapshot.inputs()
    check(baseline["source"] == run.SOURCE and pins["player"]["tag"] == "v0.0.67", "frozen source")
    data = read_copy(root)
    normal, linked, step, playlist = profile(data, "normal", platform, baseline)
    portable, other, portable_step, _ = profile(data, "portable_data", platform, baseline)
    check(linked & other and step != portable_step, "shared clip and independent portable setting")
    bundle = parse_json(data["backup.json"].decode())
    check(isinstance(bundle, dict) and bundle.keys() <= {"schema_version", "app_version", "exported_unix_secs", "sections"}
          and type(bundle["schema_version"]) is int and bundle["schema_version"] == 1
          and bundle["app_version"] == "0.0.67" and isinstance(bundle["sections"], dict)
          and bundle["sections"].keys() == {"keymap_json"}
          and bundle["sections"]["keymap_json"] == data["normal/keymap.json"].decode(), "keymap-only backup")
    if "exported_unix_secs" in bundle:
        stamp_value = bundle["exported_unix_secs"]
        check(type(stamp_value) is int and 0 <= stamp_value < 2**64, "backup time")
    check(data["list.m3u8"] == playlist, "ordinary queue and external playlist")
    if against is not None:
        saved = read_copy(against)
        check(not root.samefile(against) and saved == data, "separate identical saved copy required")
    return dict(kind="provided-copy", reference_capture="unverified", source=run.SOURCE, platform=platform,
                normal=normal, portable_data=portable, shared_favorites_with_progress=len(linked & other),
                compared=against is not None, sha256={k: sha256(v).hexdigest() for k, v in data.items()})


class Parser(argparse.ArgumentParser):
    def error(self, message):
        self.exit(2, "Invalid arguments. Use --help.\n")


def main():
    parser = Parser(description=__doc__, allow_abbrev=False)
    parser.add_argument("platform", choices=("windows", "macos"), help="source system of both copies")
    parser.add_argument("root", type=Path, help="prepared copy with normal/, portable_data/, backup.json and list.m3u8")
    parser.add_argument("--against", type=Path, help="compare selected bytes to a separate saved copy")
    args = parser.parse_args()
    try:
        report = inspect(args.root, args.platform, args.against)
    except Rejected as exc:
        print("Rejected:", exc, file=sys.stderr)
        return 1
    except (OSError, RuntimeError, ValueError, TypeError, KeyError, OverflowError):
        print("Rejected: unreadable copy or invalid format", file=sys.stderr)
        return 1
    print(json.dumps(report, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
