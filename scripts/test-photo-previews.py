#!/usr/bin/env python3
"""Verify visible camera and JPEG XL previews with synthetic local files.

On Windows the desktop rectangle must be unobstructed. Screenshots stay
inside a disposable profile. The receipt contains only sampled colours and
the stage, dimensions and selection observed in each generation.
"""

import argparse
import math
import os
from pathlib import Path
import runpy
import struct
import sys
import tempfile

import photo_frames as frames
from run_evidence import record_run

ROOT = Path(__file__).resolve().parents[1]
SAMPLES = ROOT / "tests/fixtures/preview"
PIPE = runpy.run_path(str(ROOT / "scripts/test-photo-pipeline.py"))
UI = PIPE["UI"]
check, interaction, reply, wait = (UI[k] for k in ("check", "interaction", "reply", "wait"))

# The sensor and the reduced image use deliberately different quadrants.
# Expected RGB values are already in display order after orientation 6.
SENSOR = [(102, 102, 232), (255, 30, 30), (250, 250, 76), (63, 255, 63)]
JPEG = [(240, 10, 4), (4, 10, 240), (10, 240, 4), (240, 240, 8)]
PLAIN = [(245, 8, 14), (8, 248, 9), (6, 11, 243), (242, 236, 12)]
ALPHA = [(245, 8, 14), (6, 200, 7), (3, 6, 150), (0, 0, 0)]
SEQUENCE = ("plain.jxl", "alpha.jxl", "right.dng", "strips.dng",
            "truncated.dng", "plain.jxl", "truncated.jxl", "right.dng")


def split_sensor(source):
    """Make a valid two-strip version of the known little-endian DNG.

    macOS must now use the embedded JPEG as well. The sensor bytes are
    unchanged. Only RowsPerStrip and the offset/count arrays differ.
    """
    data = bytearray(source)

    def value(directory, tag):
        count, = struct.unpack_from("<H", data, directory)
        for index in range(count):
            pos = directory + 2 + index * 12
            if struct.unpack_from("<H", data, pos)[0] == tag:
                return pos + 8
        raise ValueError(f"missing DNG fixture field {tag}")

    def number(pos):
        return struct.unpack_from("<I", data, pos)[0]

    sensor = number(number(value(8, 330)))
    start = number(value(sensor, 273))
    size = number(value(sensor, 279))
    if size != 384 * 256 * 2 or start + size > len(data):
        raise ValueError("unexpected synthetic Bayer strip")
    struct.pack_into("<I", data, value(sensor, 278), 128)
    for tag, pair in ((273, (start, start + size // 2)), (279, (size // 2, size // 2))):
        struct.pack_into("<II", data, value(sensor, tag) - 4, 2, len(data))
        data.extend(struct.pack("<II", *pair))
    return bytes(data)


def fixtures():
    data = {name: (SAMPLES / name).read_bytes() for name in ("plain.jxl", "alpha.jxl", "right.dng")}
    data["strips.dng"] = split_sensor(data["right.dng"])
    data["truncated.jxl"] = data["plain.jxl"][:-1]
    data["truncated.dng"] = data["right.dng"][:4096]
    return data


def expected(name, platform):
    if name.endswith(".dng"):
        embedded = name == "strips.dng" or platform == "windows"
        return [256, 384], [128, 192] if embedded else [256, 384], embedded, JPEG if embedded else SENSOR
    return [192, 128], [192, 128], False, ALPHA if name == "alpha.jxl" else PLAIN


def matches(pixels, colors):
    # Partly transparent channels tolerate nonlinear compositor blending.
    # An opaque or missing blue quadrant and an opaque yellow corner must fail.
    tolerance = 94 if colors is SENSOR else 48
    return (isinstance(pixels, list) and len(pixels) == 4 and all(
        isinstance(p, list) and len(p) == 3 and all(type(v) is int and 0 <= v <= 255 for v in p)
        and math.dist(p, color) < tolerance
        for p, color in zip(pixels, colors, strict=True)
    ))


def verify_observations(data, platform=None):
    platform = platform or ("macos" if sys.platform == "darwin" else "windows")
    if (platform not in {"windows", "macos"} or not isinstance(data, list)
            or len(data) != len(SEQUENCE)):
        raise ValueError("missing preview observations")
    generation = -1
    indices = {}
    for name, row in zip(SEQUENCE, data, strict=True):
        base = {"name", "generation", "selected", "failed"}
        if (not isinstance(row, dict) or row.get("name") != name
                or type(row.get("generation")) is not int or row["generation"] <= generation
                or type(row.get("selected")) is not int or not 0 <= row["selected"] < 6
                or row["selected"] != indices.setdefault(name, row["selected"])):
            raise ValueError(f"wrong selection or generation for {name}")
        generation = row["generation"]
        if name.startswith("truncated."):
            if set(row) != base or row["failed"] is not True:
                raise ValueError(f"incomplete {name} appeared to succeed")
            continue
        source, output, embedded, colors = expected(name, platform)
        if (set(row) != base | {"source", "output", "embedded", "stage", "pixels"}
                or row["failed"] is not False or row["embedded"] is not embedded
                or row["stage"] != ("preview" if embedded else "full")
                or row["source"] != source or row["output"] != output
                or not all(type(n) is int for n in row["source"] + row["output"])
                or not matches(row["pixels"], colors)):
            raise ValueError(f"bad preview for {name}")
    if len(set(indices.values())) != len(indices):
        raise ValueError("multiple preview files shared a selection")


def visible(session, path, generation, platform):
    snapshot = session.private_dir / "preview.png"
    colors = expected(path.name, platform)[-1]

    def read():
        state = reply(session, "state")
        rect, width = frames.video_rect(state), frames.window_width(state)
        if not (rect and len(rect) == 4 and min(rect[2:]) > 0 and width):
            return None
        snapshot.unlink(missing_ok=True)
        check(session.snap(snapshot), "cannot capture preview window")
        image = frames.capture_srgb(snapshot, UI["ui"])
        x, y, w, h = rect
        scale = image.width / width
        # Stay inside these small fixtures even at their natural size.
        return [list(frames.pixel(image, (x + w / 2) * scale + dx, (y + h / 2) * scale + dy))
                for dy in (-30, 30) for dx in (-30, 30)]

    result = wait(read, lambda p: matches(p, colors), f"visible colours for {path.name}", timeout=8)
    row = interaction(session)
    check(row["photo_generation"] == generation and row["media_ready"] and not row["photo_open_failed"]
          and reply(session, f"photo-path-matches {path}") == "true", "media changed during capture")
    return result


def exercise(session, album):
    reply(session, "focus-window 0")
    session.resize(900, 680)
    platform = "macos" if sys.platform == "darwin" else "windows"
    observations = []
    for name in SEQUENCE:
        path = album / name
        bad = name.startswith("truncated.")
        if bad:
            last = interaction(session)
            session.send(f"open {path}")
            state = wait(lambda: interaction(session),
                         lambda t: t["photo_generation"] > last["photo_generation"] and t["photo_open_failed"]
                         and t["photo_target_index"] is not None
                         and t["photo_target_index"] != last["photo_target_index"], f"reject {name}")
        else:
            state = PIPE["opened"](session, path, native=True)
        row = dict(name=name, generation=state["photo_generation"], selected=state["photo_target_index"],
                   failed=state["photo_open_failed"])
        if not bad:
            row.update(source=state["photo_source_size"], output=state["photo_output_size"],
                       embedded=state["photo_embedded_preview"], stage=state["photo_stage"],
                       pixels=visible(session, path, row["generation"], platform))
        observations.append(row)
    return observations


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--allow-desktop-capture", action="store_true")
    args = parser.parse_args()
    try:
        UI["require_frozen_checkout"]("test-photo-previews.py")
    except ValueError as error:
        parser.error(str(error))
    if os.name == "nt" and not args.allow_desktop_capture:
        parser.error("Windows requires --allow-desktop-capture on an isolated desktop.")
    binary = args.bin.resolve()
    target = ROOT / "target/v2-contracts/photo-previews.json"
    with (tempfile.TemporaryDirectory(prefix="iris-previews-") as tmp,
          record_run(ROOT, {"photo-previews": target}, "release" if args.release else "debug") as run):
        executable = run.watch(binary)
        album = Path(tmp).resolve()
        digests = {}
        for name, data in fixtures().items():
            (album / name).write_bytes(data)
            digests[name] = run.watch(album / name)
        profile = tempfile.TemporaryDirectory(prefix="iris-preview-profile-")
        with profile, UI["IrisHarnessSession"](binary, timeout=30, profile=profile) as session:
            observations = exercise(session, album)
            UI["close_last_window"](session, "photo-previews")
        verify_observations(observations)
        run.passed("photo-previews", dict(observations=observations, executable_sha256=executable, fixtures=digests),
                   executable, digests)
    print("Verified RAW and JPEG XL pixels, orientation, embedded previews and recovery after truncation.")


if __name__ == "__main__":
    main()
