"""M0-2a. Compare two offline Windows or macOS window captures. Never updates either set.

Each folder contains shots.json and ten sRGB RGB8 PNGs. See docs/TESTING.md.
The first run is pinned to the frozen source. Without --candidate, replay that
same build. Exit 0 for equal pixels, 1 for differences, 2 for invalid inputs.
No exit code establishes capture provenance, focus, accessibility or approval.
"""

import argparse
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
import re
import stat
import struct
import sys
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
try:
    import legacy_snapshot
    from plugin_ui_codecs import decode_png
    from run_evidence import COMMIT, DIGEST, parse_evidence_json
finally:
    del sys.path[0]

SCENES = ("empty", "video", "fullscreen", "sidebar", "palette", "photo", "audio", "settings", "narrow", "floating")
BUILD = ("source_commit", "version", "binary_sha256")
ENV = ("platform", "host_sha256", "fonts_sha256", "media_sha256", "steps_sha256", "capture")
MAX_PIXELS = 4096 * 4096
TILE = 64


class Invalid(ValueError):
    """Only fixed labels may be included in public diagnostics."""


def require(condition, message):
    if not condition:
        raise Invalid(message)


def read(folder, name, limit):
    path = folder / name
    try:
        for entry, check in ((folder, stat.S_ISDIR), (path, stat.S_ISREG)):
            info = entry.lstat()
            require(check(info.st_mode) and not (
                getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
            ), name + " linked or invalid")
        require(info.st_nlink == 1 and 0 < info.st_size <= limit, name + " linked or invalid size")
        with path.open("rb") as stream:
            data = stream.read(info.st_size + 1)
        require(len(data) == info.st_size, name + " changed size")
        return data
    except OSError:
        raise Invalid(name + " missing or unreadable") from None


def manifest(folder):
    raw = read(folder, "shots.json", 64 * 1024)
    data = parse_evidence_json(raw)
    require(type(data) is dict and set(data) == {"schema", "run_id", *BUILD, *ENV, "scenes"}
            and data["schema"] == "iris.visual-replay/1", "unexpected shots.json format")
    require(data["platform"] in ("windows", "macos") and data["capture"] == "own-window",
            "unsupported platform or capture")
    require(re.fullmatch("[0-9a-f]{32}", data["run_id"]) and COMMIT.fullmatch(data["source_commit"])
            and re.fullmatch(r"0\.0\.[0-9]+", data["version"]),
            "invalid run or version")
    for key in (*ENV, *BUILD):
        if key.endswith("_sha256"):
            require(DIGEST.fullmatch(data[key]), "invalid " + key)
    scenes = data["scenes"]
    require(type(scenes) is dict and set(scenes) == set(SCENES), "expected all ten scenes")
    seen = set()
    for name in SCENES:
        row = scenes[name]
        require(type(row) is dict and set(row) == {"window", "logical_size", "scale_percent", "png_sha256"},
                name + " invalid scene")
        require(row["window"] in ("main", name) and (name != "floating" or row["window"] == name),
                name + " unexpected window")
        size, scale = row["logical_size"], row["scale_percent"]
        require(type(size) is list and len(size) == 2 and all(type(n) is int and n > 0 for n in size)
                and type(scale) is int and scale > 0 and (name != "narrow" or size[0] == 824),
                name + " invalid logical size or scale")
        w, h = row["physical_size"] = [(n * scale + 50) // 100 for n in size]
        require(0 < w * h <= MAX_PIXELS, name + " invalid pixel count")
        require(DIGEST.fullmatch(row["png_sha256"]) and row["png_sha256"] not in seen,
                name + " invalid or repeated PNG digest")
        seen.add(row["png_sha256"])
    return data, sha256(raw).hexdigest()


def image(folder, name, row):
    """Before the shared decoder, reject alpha, profiles, bad CRCs and oversized streams."""
    w, h = row["physical_size"]
    data = read(folder, name + ".png", 64 * 1024 * 1024)
    require(sha256(data).hexdigest() == row["png_sha256"], name + " PNG digest changed")
    header = struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)
    require(data.startswith(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR" + header), name + " expected RGB8 PNG at declared size")
    offset = 8
    remaining = h * (1 + 3 * w)
    decoder = zlib.decompressobj()
    while offset + 12 <= len(data):
        length, tag = struct.unpack_from(">I4s", data, offset)
        end = offset + 8 + length
        require(end + 4 <= len(data) and zlib.crc32(data[offset + 4:end]) == struct.unpack_from(">I", data, end)[0],
                name + " damaged PNG")
        if tag == b"IEND":
            require(end + 4 == len(data) and not length and remaining == 0 and decoder.eof
                    and not decoder.unused_data, name + " incomplete or trailing PNG data")
            return decode_png(data)
        if offset != 8:
            require(tag == b"IDAT", name + " expected normalized sRGB PNG without metadata")
            remaining -= len(decoder.decompress(data[offset + 8:end], remaining + 1))
            require(remaining >= 0, name + " excessive decompressed size")
        offset = end + 4
    raise Invalid(name + " missing PNG end")


def difference(before, after):
    """Compare every pixel, even on Retina displays. Coordinates are half-open, relative to the window."""
    w, h = before.width, before.height
    require((w, h) == (after.width, after.height), "window size mismatch")
    left, top, right, bottom = w, h, 0, 0
    count = peak = 0
    tiles = Counter()
    for y in range(h):
        start = y * 3 * w
        a, b = (img.rgb[start:start + 3 * w] for img in (before, after))
        if a == b:
            continue
        top, bottom = min(top, y), y + 1
        for i in range(0, len(a), 3):
            if a[i:i + 3] == b[i:i + 3]:
                continue
            x = i // 3
            left, right = min(left, x), max(right, x + 1)
            count += 1
            peak = max(peak, abs(a[i] - b[i]), abs(a[i + 1] - b[i + 1]), abs(a[i + 2] - b[i + 2]))
            tiles[x // TILE * TILE, y // TILE * TILE] += 1
    return dict(physical_size=[w, h], changed_pixels=count, max_channel_delta=peak,
                bounds_px=[left, top, right, bottom] if count else None,
                hotspots_px=[[x, y, min(w, x + TILE), min(h, y + TILE), n]
                             for (x, y), n in tiles.most_common(5)])


def compare(old, new, candidate):
    a, old_hash = manifest(old)
    b, new_hash = manifest(new)
    baseline, _ = legacy_snapshot.inputs()
    require((a["source_commit"], a["version"]) == (baseline["source"], baseline["guide"]["player"]),
            "reference is not frozen source")
    require(a["run_id"] != b["run_id"], "same run")
    if candidate:
        require(a["source_commit"] != b["source_commit"] and a["binary_sha256"] != b["binary_sha256"],
                "candidate must be a distinct revision and binary")
    expected = candidate or [a[key] for key in BUILD]
    for key, value in zip(BUILD, expected, strict=True):
        require(b[key] == value, "mismatched " + key)
    for key in ENV:
        require(a[key] == b[key], "different " + key)
    for name in SCENES:
        for key in ("logical_size", "scale_percent", "window"):
            require(a["scenes"][name][key] == b["scenes"][name][key], name + " different " + key)
    scenes = {}
    for name in SCENES:
        left, right = (d["scenes"][name] for d in (a, b))
        metrics = difference(image(old, name, left), image(new, name, right))
        scenes[name] = dict(metrics, window=left["window"], logical_size=left["logical_size"],
                            scale_percent=left["scale_percent"])
    return dict(schema="iris.visual-diff/1", review="pending-human-review", platform=a["platform"],
                manifests_sha256=[old_hash, new_hash], builds=[{k: d[k] for k in BUILD} for d in (a, b)],
                scenes=scenes)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("reference", type=Path)
    parser.add_argument("replay", type=Path)
    parser.add_argument("--candidate", nargs=3, metavar=("COMMIT", "VERSION", "BINARY_SHA256"))
    args = parser.parse_args(argv)
    try:
        result = compare(args.reference, args.replay, args.candidate)
    except (OSError, ValueError, TypeError, KeyError, RecursionError, zlib.error) as exc:
        reason = str(exc) if isinstance(exc, Invalid) else "invalid manifest, version pins or image"
        print(json.dumps({"error": reason}))
        return 2
    print(json.dumps(result, sort_keys=True, indent=2))
    return int(any(row["changed_pixels"] for row in result["scenes"].values()))


if __name__ == "__main__":
    sys.exit(main())
