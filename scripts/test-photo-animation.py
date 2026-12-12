#!/usr/bin/env python3
"""Check native animation timing and visible pixels using only synthetic local media.

Run on an unobstructed test desktop. Screenshots remain in the disposable profile.
Windows requires explicit permission to capture this window's desktop rectangle.
"""

import argparse
import math
import os
from pathlib import Path
import runpy
import tempfile
import time

from photo_animation import HOLDS, MOTION, STILLS, write_samples
from photo_frames import capture_srgb, pixel, video_rect, window_width
from run_evidence import record_run

ROOT = Path(__file__).resolve().parents[1]
PIPELINE = runpy.run_path(str(ROOT / "scripts/test-photo-pipeline.py"))
UI = PIPELINE["UI"]
check, interaction, key, reply, wait = (UI[k] for k in ("check", "interaction", "key", "reply", "wait"))

# Independent oracle. Each pair is the left and right side of the visible image.
COLORS = {"R": (255, 0, 0), "G": (0, 255, 0), "B": (0, 0, 255),
          "M": (255, 0, 255), "Y": (255, 255, 0), "O": (127, 128, 0)}
LAYOUTS = {
    "motion.gif": ("RR", "GG", "GG", "BB", "RR"),
    "motion.apng": ("RR", "GG", "GG", "BB", "RR"),
    "poster.png": ("RR", "OR", "OR", "RB", "RR"),
    "motion.webp": ("RR", "GR", "GR", "GB", "RR"),
    "still.png": ("MM", "MM"),
    "still.webp": ("YY", "YY"),
}
PAUSE_MS = max(HOLDS) + 200


def verify_observations(data):
    if not isinstance(data, dict) or set(data) != {"samples", "loop_file"}:
        raise ValueError("invalid animation receipt")
    if data["loop_file"] != ["no", "no"]:
        raise ValueError("mpv loop setting changed")
    if not isinstance(data["samples"], dict) or data["samples"].keys() != LAYOUTS.keys():
        raise ValueError("missing or unexpected media")
    for name, layouts in LAYOUTS.items():
        rows = data["samples"][name]
        sequence = (1, 2, 2, 3, 4) if name in MOTION else (0, 0)
        if not isinstance(rows, list) or len(rows) != len(sequence):
            raise ValueError(f"missing captures for {name}")
        previous = -1
        for row, index, layout in zip(rows, sequence, layouts, strict=True):
            if (not isinstance(row, dict) or set(row) != {"frame", "paused", "ms", "rgb"}
                    or type(row["frame"]) is not int or row["frame"] != index
                    or row["paused"] is not (index == 2)
                    or type(row["ms"]) is not int or not previous < row["ms"] <= 60_000):
                raise ValueError(f"wrong playback state for {name}")
            previous = row["ms"]
            if not isinstance(row["rgb"], list) or len(row["rgb"]) != 2:
                raise ValueError(f"missing pixels for {name}")
            for rgb, expected in zip(row["rgb"], layout, strict=True):
                if (not isinstance(rgb, list) or len(rgb) != 3
                        or not all(type(v) is int and 0 <= v <= 255 for v in rgb)
                        or math.dist(rgb, COLORS[expected]) > 72):
                    raise ValueError(f"wrong pixels for {name} frame {index}, expected {layout}, got {row['rgb']}")
        start = 1 if name in MOTION else 0
        if rows[start + 1]["ms"] - rows[start]["ms"] < PAUSE_MS:
            raise ValueError(f"insufficient observation of stationary pixels for {name}")
        if name in MOTION and rows[-1]["ms"] - rows[-2]["ms"] < HOLDS[-1] // 2:
            raise ValueError(f"did not observe the last frame's delay for {name}")


def observe(s, path):
    animated = path.name in MOTION
    first = PIPELINE["opened"](s, path, native=True if animated else None)
    generation = first["photo_generation"]
    start = time.monotonic()
    shots = []

    def state():
        current = interaction(s)
        check(current["photo_generation"] == generation and current["media_ready"], "media changed during sample")
        check(current["photo_animated"] is animated, f"wrong animation detection for {path.name}")
        return current["photo_animation_frame"], current["photo_animation_paused"]

    def reach(ordinal, paused=False):
        current = wait(state, lambda row: row[0] >= ordinal, f"{path.name} frame {ordinal}")
        check(current == (ordinal, paused), f"{path.name} wanted frame {ordinal} paused={paused}, got {current}")

    def capture(ordinal, paused=False):
        reach(ordinal, paused)
        # The DComp and Core Animation commits are asynchronous. Anchor the
        # screenshot between two observations of the same displayed frame.
        time.sleep(0.08)
        line = reply(s, "state")
        rect, width = video_rect(line), window_width(line)
        check(rect and min(rect[2:]) > 0 and width and width > 0, "missing video viewport")
        frame, frozen = state()
        check((frame, frozen) == (ordinal, paused), "missed animation frame before capture")
        destination = s.private_dir / f"{path.name}-{len(shots)}.png"
        elapsed = round((time.monotonic() - start) * 1000)
        check(s.snap(destination), "could not capture animation window")
        check(state() == (frame, frozen), "animation advanced during capture")
        shots.append((destination, rect, width, dict(frame=frame, paused=frozen, ms=elapsed)))

    if animated:
        capture(1)
        reach(2)
        key(s, "space")
        capture(2, True)
        time.sleep(PAUSE_MS / 1000)
        capture(2, True)
        key(s, "space")
        capture(3)
        capture(4)
    else:
        capture(0)
        time.sleep(PAUSE_MS / 1000)
        capture(0)

    # Decode after timing. The standard-library screenshot reader may take
    # longer than a frame on a high-DPI display.
    samples = []
    for screenshot, (x, y, w, h), width, row in shots:
        image = capture_srgb(screenshot, UI["ui"])
        scale = image.width / width
        row["rgb"] = [list(pixel(image, (x + w / 2) * scale + dx, (y + h / 2) * scale))
                      for dx in (-24, 24)]
        samples.append(row)
    return samples


def exercise(binary, album):
    profile = tempfile.TemporaryDirectory(prefix="iris-animation-profile-")
    with profile, UI["IrisHarnessSession"](binary, timeout=30, native_photos=False, profile=profile) as s:
        reply(s, "focus-window 0")
        before = s.get_prop("loop-file")
        samples = {name: observe(s, album / name) for name in (*MOTION, *STILLS)}
        return {"samples": samples, "loop_file": [before, s.get_prop("loop-file")]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, type=Path)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--allow-desktop-capture", action="store_true")
    args = parser.parse_args()
    if os.name == "nt" and not args.allow_desktop_capture:
        parser.error("Windows requires --allow-desktop-capture on a dedicated unobstructed desktop.")
    binary = args.bin.resolve()
    result = ROOT / "target/v2-contracts/photo-animation.json"
    with (tempfile.TemporaryDirectory(prefix="iris-motion-") as tmp,
          record_run(ROOT, {"photo-animation": result}, "release" if args.release else "debug") as run):
        exe = run.watch(binary)
        album = Path(tmp).resolve() / "Frames"
        write_samples(album)
        fixtures = {name: run.watch(album / name) for name in (*MOTION, *STILLS)}
        data = exercise(binary, album)
        verify_observations(data)
        run.passed("photo-animation", dict(executable_sha256=exe, fixtures=fixtures, observations=data), exe, fixtures)
    print("Verified GIF, APNG, animated WebP, pause, resume, loop, stills and unchanged mpv loop mode.")


if __name__ == "__main__":
    main()
