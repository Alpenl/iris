"""M0-1d offline preparation for the frozen 0.0.67 profile.

create DIR writes synthetic inputs under base/ and independent single-fault
copies under cases/. verify DIR checks every byte against the fixture recipe.
restore DIR NEW copies the verified base into a new directory, never over
the sources or an existing destination. Use short, private local paths with
existing, unlinked parents. This tool never opens an application or user data.

For the separate reference run, first match M0-1a's signed release inventory.
Use clean offline Windows and macOS users or VMs with default paths. Record
normal and portable writes after two launches and a clean exit, export the
selected config and external works separately, then preserve the originals
and their hashes. Repeat each mutation on a separate copy. Confirm the real
file names, counts, identities, content, exclusions and recovery from the
preserved originals. See docs/DEVELOPMENT.md. Never mix real captures here.
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import stat
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
try:
    import legacy_snapshot
    import probe_profile_maintenance as probe
finally:
    del sys.path[0]


# Layout references at the pinned commit, all under crates/iris-core/src:
# store.rs, store/{recent,queue}.rs, keymap/mod.rs, backup.rs,
# profile_restore/paths.rs and playlist.rs. No legacy code is executed.
SOURCE = "a0453e7320117f7a67bff1612b89a83cf6a1cd97"
CLIPS = (("https://example.invalid/clip.mp4", "Clip One"),
         ("https://example.invalid/next.mp4", "第二段"))
INVENTORY = "inventory.json"
# The reviewed M0-1d fixture predates the maintenance probe's local file URI.
UNMATCHED_KEY = b"unavailable synthetic media"
DURATION_MS = 120_000
SAME_INSTANT_MS = 6_400
OUT_OF_RANGE_MS = 185_000
FIXTURE_DIRS = ("/iris-fixture/A", "/iris-fixture/B")


def encode(value):
    return json.dumps(value, ensure_ascii=False, indent=2).encode()


def metadata_payload(dir_a, dir_b, *, uri_a_clip, uri_a_photo, uri_b_clip):
    """Build frozen 0.0.67 annotations.json and folder-skips.json payloads.

    Covers:
    - two time markers at the exact same timestamp (6400 ms)
    - an out-of-range marker beyond the 120s fixture duration (185000 ms)
    - two directories containing files with the exact same filename (clip.mp4)
    - photo rating, non-default color labels, and reject/cull state
    - per-folder intro/outro skip rules across multiple folders
    """
    marks = {
        "east": dict(id="east", label="east", color="blue", position_ms=str(SAME_INSTANT_MS)),
        "west": dict(id="west", label="west", color="orange", position_ms=str(SAME_INSTANT_MS)),
        "beyond": dict(id="beyond", label="beyond duration", color=None, position_ms=str(OUT_OF_RANGE_MS)),
    }
    annotations = {
        uri_a_clip: dict(rating=4, color="green", rejected=False, markers=marks),
        uri_a_photo: dict(rating=5, color="purple", rejected=True, markers={}),
        uri_b_clip: dict(rating=1, color="red", rejected=True, markers={}),
    }
    folder_skips = dict(version=1, folders={
        dir_a: dict(intro_seconds=8, outro_seconds=35),
        dir_b: dict(intro_seconds=15, outro_seconds=12),
    })
    return annotations, folder_skips


def legacy_files():
    # Share the writer, but keep the reviewed synthetic identity stable.
    with tempfile.TemporaryDirectory(prefix="") as tmp:
        root = Path(tmp).resolve(strict=True)
        probe.legacy_source(root, unmatched_key=UNMATCHED_KEY)
        files = {name.as_posix(): (root / name).read_bytes()
                 for name, (mode, *_) in probe.snapshot(root).items() if stat.S_ISREG(mode)}
    uri, title = CLIPS[0]
    key = uri.encode().hex()
    files["records.tsv"] = f"{key}\t1\t42.500\t120.000\n".encode()
    files["recent.tsv"] = f"{key}\t{title.encode().hex()}\n".encode()
    queue = dict(version=1, order="sequential", items=[
        dict(uri=url, title=text, kind="video") for url, text in CLIPS
    ])
    files["queue.json"] = json.dumps(queue, ensure_ascii=False, separators=(",", ":")).encode()
    # Include physical store lock files, distinct same-name objects, photo
    # marks, same-instant markers and an out-of-range marker. Neither
    # directory is granted by this fixture.
    files["annotations.lock"] = files["folder-skips.lock"] = b""
    dir_a, dir_b = FIXTURE_DIRS
    annotations, folder_skips = metadata_payload(
        dir_a,
        dir_b,
        uri_a_clip=f"file://{dir_a}/clip.mp4",
        uri_a_photo=f"file://{dir_a}/photo.jpg",
        uri_b_clip=f"file://{dir_b}/clip.mp4",
    )
    files["annotations.json"] = encode(annotations)
    files["folder-skips.json"] = encode(folder_skips)
    files["keymap.json"] = encode(dict(scheme="iris_default", overrides={"toggle_loop": "k"},
                                       extra_bindings={"seek_forward": ["d", "alt-d"]}))
    return files


def corpus():
    baseline, pins = legacy_snapshot.inputs()
    probe.require(baseline["source"] == SOURCE and pins["player"]["tag"] == "v0.0.67",
                  "review the frozen source before changing profile fixtures")
    profile = legacy_files()
    files = {"base/p/" + name: data for name, data in profile.items()}
    # A keymap-only configuration export, a separate portable fixture and
    # external works. Locks, attachments and the exclusion marker do not
    # belong in these outputs. The portable settings are independent.
    files["base/backup.json"] = encode(dict(schema_version=1, app_version="0.0.67",
                                             sections=dict(keymap_json=profile["keymap.json"].decode())))
    for name in ("keymap.json", "records.tsv", "recent.tsv", "queue.json", "annotations.json", "folder-skips.json"):
        files["base/portable_data/" + name] = profile[name]
    files["base/portable_data/settings.conf"] = b"seek_step = 8\n"
    files["base/works/list.m3u8"] = ("#EXTM3U\n" + "".join(
        f"#EXTINF:-1,{title}\n{uri}\n" for uri, title in CLIPS)).encode()
    files["base/works/frame.jpg"] = probe.FRAME
    frame, = (name for name in profile if name.endswith("/" + probe.FRAME_DIGEST + ".jpg"))
    settings = probe.SETTINGS
    annotations_doc = json.loads(profile["annotations.json"])
    unattributable_annotations = dict(annotations_doc)
    unattributable_annotations[CLIPS[0][0]] = dict(rating=3, color="yellow", rejected=False, markers={})
    edited_annotations = json.loads(profile["annotations.json"])
    edited_annotations[f"file://{FIXTURE_DIRS[0]}/clip.mp4"]["rating"] = 5
    edited_skips = json.loads(profile["folder-skips.json"])
    edited_skips["folders"][FIXTURE_DIRS[0]]["intro_seconds"] = 20
    # Expectations are for selective Next import, never for the old writer.
    # A journal *name* is enough to block both commands. Never invent a journal.
    blocked = dict(preferences="unfinished", note="unfinished")
    invalid = dict(preferences="legacy", note="ready")
    cases = {
        "a": ("annotations.json", profile["annotations.json"][:-1], "truncated metadata",
              dict(annotations="invalid", preserve_original=True)),
        "f": ("folder-skips.json", profile["folder-skips.json"].replace(b'"version": 1', b'"version": 2'),
              "unknown folder version", dict(folder_skips="invalid", preserve_original=True)),
        "m": ("annotations.json", encode(unattributable_annotations), "unattributable remote annotation",
              dict(annotations="unmatched", reason="non-local", preserve_original=True)),
        "g": ("annotations.json", encode(edited_annotations), "annotation edit after base import",
              dict(annotations="conflict", preserve_original=True)),
        "s": ("folder-skips.json", encode(edited_skips), "folder skip edit after base import",
              dict(folder_skips="conflict", preserve_original=True)),
        "r": (".iris-profile-restore", b"", "pending restore", blocked),
        "p": (".iris-portable-import", b"", "pending portable import", blocked),
        "d": ("settings.conf", settings + b"seek_step=8\n", "duplicate", invalid),
        "t": ("settings.conf", settings[:-1], "truncated", invalid),
        "u": ("settings.conf", settings + b"future_key=keep\n", "unknown setting",
              dict(preferences="ready", omitted=5)),
        "c": ("settings.conf", settings.replace(b"step=2.5", b"step=8"), "edit after base import",
              dict(preferences="conflict")),
        "x": ("records.tsv", profile["records.tsv"][:-1] + b"\tfuture=keep\n", "extra column",
              dict(records_import="pending", preserve_original=True)),
        "j": (frame, probe.FRAME[:-2], "truncated JPEG",
              dict(note="ready", damaged=1, missing=1, frames_to_copy=0)),
    }
    for label, (name, changed, *_) in cases.items():
        files.update({"cases/" + label + "/" + path: data
                      for path, data in (profile | {name: changed}).items()})
    inventory = {
        "kind": "synthetic-only", "reference_capture": "pending M0-1a and M0-1d",
        "source": SOURCE, "tag": pins["player"]["tag"],
        "base": {
            "p": dict(favorites=1, recent=1, progress=1, queue=2, notes=2, referenced_frames=2,
                      valid_frames=1, missing_frames=1, unmatched_stem=sha256(UNMATCHED_KEY).hexdigest(),
                      primary_overrides=1, extra_bindings=2),
            "relations": dict(favorite_recent_and_progress=CLIPS[0][0], position_ms=42500,
                              duration_ms=DURATION_MS, queue_and_m3u8=[uri for uri, _ in CLIPS],
                              notes_attachment_and_external_jpeg=probe.FRAME_DIGEST),
            "backup.json": "keymap only", "portable_data": "7 independent files, seek_step 8",
            "annotations": dict(items=3, markers=3, same_instant=2, position_ms=SAME_INSTANT_MS,
                                out_of_range_ms=OUT_OF_RANGE_MS, duration_ms=DURATION_MS,
                                rejected=2, ratings=[4, 5, 1], colors=["green", "purple", "red"],
                                same_filename="clip.mp4", directories=list(FIXTURE_DIRS)),
            "folder_skips": dict(items=2, folders=list(FIXTURE_DIRS), intro=[8, 15], outro=[35, 12]),
            "works": "2 external originals, outside profile and backup",
            "preferences": dict(differences=2, omitted=4, repeat="already-matches"),
            "note": dict(issues=1, preserve_original=True, repeat="already-matches"),
            "preserve_only": ["records.tsv", "recent.tsv", "queue.json", "keymap.json"],
        },
        "cases": {key: dict(changed=name, mutation=mutation, expected=expected)
                  for key, (name, _, mutation, expected) in cases.items()},
        "sha256": {name: sha256(data).hexdigest() for name, data in sorted(files.items())},
    }
    files[INVENTORY] = encode(inventory) + b"\n"
    return files


def directory(path):
    info = path.lstat()
    probe.require(stat.S_ISDIR(info.st_mode) and not redirected(info), "expected private directory")


def redirected(info):
    return getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT


def check_parents(root, source=None):
    probe.require(".." not in root.parts, "choose a direct path")
    for parent in reversed(root.absolute().parents):
        directory(parent)
        if source is not None:
            probe.require(not parent.samefile(source), "restore outside the fixture")


def write(root, files, source=None):
    check_parents(root, source)
    root.mkdir(mode=0o700)
    for name, data in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        probe.create(path, data)


def checked_file(path, expected):
    info = path.lstat()
    probe.require(stat.S_ISREG(info.st_mode) and not redirected(info) and info.st_nlink == 1
                  and info.st_size == len(expected), "unexpected fixture file or size")
    with path.open("rb") as stream:
        data = stream.read(len(expected) + 1)
    probe.require(data == expected, "fixture bytes changed")
    return data


def checked_tree(root, expected):
    # Authorize names from the recipe only. Do not recurse through unknown
    # entries, read oversized files, or let a rewritten manifest select data.
    children = {}
    for name in expected:
        path = Path(name)
        while path.parts:
            children.setdefault(path.parent, set()).add(path.name)
            path = path.parent
    for relative in sorted(children, key=lambda path: len(path.parts)):
        folder = root / relative
        directory(folder)
        probe.require({item.name for item in folder.iterdir()} == children[relative],
                      "unexpected or missing fixture entry")
    return {name: checked_file(root / name, data) for name, data in expected.items()}


def run(action, root, destination=None):
    files = corpus()
    if action == "create":
        write(root, files)
    check_parents(root)
    directory(root)
    checked_file(root / INVENTORY, files[INVENTORY])
    if action == "restore":
        # Broken working copies never supply bytes to recovery. Verify the
        # entire base before creating anything, then use those same bytes.
        base = {name.removeprefix("base/"): data for name, data in files.items() if name.startswith("base/")}
        originals = checked_tree(root / "base", base)
        write(destination, originals, source=root)
        checked_tree(destination, base)
    else:
        checked_tree(root, files)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="action", required=True)
    for command in ("create", "verify", "restore"):
        child = commands.add_parser(command)
        child.add_argument("root", type=Path)
        if command == "restore":
            child.add_argument("destination", type=Path)
    args = parser.parse_args()
    run(**vars(args))
    print("Synthetic legacy fixture checked. Reference capture pending.")


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, ValueError) as error:
        reason = error if isinstance(error, RuntimeError) else type(error).__name__
        print(f"legacy-profile failed: {reason}", file=sys.stderr)
        sys.exit(1)
