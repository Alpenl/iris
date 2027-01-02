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
          "M": (255, 0, 255), "Y": (255, 255, 0), "O": (127, 128, 0), "C": (14, 15, 17)}
LAYOUTS = {
    "motion.gif": ("RR", "GG", "GG", "BB", "RR"),
    "motion.apng": ("RR", "GG", "GG", "BB", "RR"),
    "poster.png": ("RR", "OR", "OR", "RB", "RR"),
    "motion.webp": ("RR", "GR", "GR", "GB", "RR"),
    "still.png": ("MM", "MM"),
    "still.webp": ("YY", "YY"),
    "still.bmp": ("GG", "GG"),
    "panorama.bmp": ("BB", "BB"),
}
PAUSE_MS = max(HOLDS) + 200
# The mpv load event precedes presentation. Track any outgoing surface until
# the first new pixels, then require another matching still after a full hold.
OUTGOING = {"still.png": "RR", "still.webp": "MM", "still.bmp": "YY", "panorama.bmp": "GG"}
PRESENTATION_LIMIT_MS = 1000
# The first transition exercises a cold swap chain. Repeat with a populated
# buffer so a previous still cannot stand in for the next native scene.
# Leave blue in mpv after each round. Accidentally revealing it during
# the next red → magenta handoff must fail, even on the third iteration.
HANDOFF = ("motion.webp", *STILLS)
REPEATS = 2


def verify_pixels(pixels, layout, name, *, tolerance=72):
    if not isinstance(pixels, list) or len(pixels) != 2:
        raise ValueError(f"missing pixels for {name}")
    for rgb, expected in zip(pixels, layout, strict=True):
        if (not isinstance(rgb, list) or len(rgb) != 3
                or not all(type(v) is int and 0 <= v <= 255 for v in rgb)
                or math.dist(rgb, COLORS[expected]) > tolerance):
            raise ValueError(f"wrong pixels for {name}, expected {layout}, got {pixels}")


def verify_outgoing(pixels, name):
    # The compositor may still show the default theme's opaque #0E0F11
    # loading cover after GPUI submits the new scene. Neither that cover
    # nor the previous image counts as a presented still.
    try:
        verify_pixels(pixels, OUTGOING[name], "outgoing surface")
    except ValueError:
        verify_pixels(pixels, "CC", "loading cover", tolerance=2)


PHASES = ("pause", "private", "public", "playing", "missing", "continued",
          "covered", "held", "revealed", "resumed", "final")


def verify_foreground(rows):
    if not isinstance(rows, dict) or set(rows) != {*PHASES, "pixels"}:
        raise ValueError("incomplete foreground animation observations")
    previous = None
    for phase in PHASES:
        row = rows[phase]
        private = phase in ("private", "revealed")
        covered = phase in ("covered", "held")
        visible = not (private or covered)
        if (not isinstance(row, dict)
                or set(row) != {"frame", "generation", "ms", "paused", "private", "covered", "match"}
                or not all(type(row[k]) is int for k in ("frame", "generation", "ms"))
                or row["generation"] < 1 or row["frame"] < 4 or not 0 <= row["ms"] <= 60_000
                or row["paused"] is not (phase in ("pause", "private", "public", "final"))
                or row["private"] is not private or row["covered"] is not covered
                or row["match"] is not visible):
            raise ValueError(f"incorrect foreground state during {phase}")
        if previous is not None:
            advance = row["frame"] - previous["frame"]
            changed = row["generation"] - previous["generation"]
            if (row["ms"] < previous["ms"] or advance < 0 or changed < 0
                    or (changed > 0) != (phase in ("missing", "covered"))
                    or (phase in ("private", "public", "held") and advance)
                    or (phase in ("playing", "continued", "revealed", "resumed") and not advance)
                    or (phase in ("public", "held") and row["ms"] - previous["ms"] < PAUSE_MS)):
                raise ValueError(f"incorrect foreground transition during {phase}")
        previous = row
    color = "RGB"[(rows["final"]["frame"] - 1) % 3]
    verify_pixels(rows["pixels"], color * 2, "resumed GIF")


def verify_observations(data):
    if not isinstance(data, dict) or set(data) != {"samples", "loop_file", "foreground", "handoffs"}:
        raise ValueError("invalid animation receipt")
    verify_foreground(data["foreground"])
    if data["loop_file"] != ["no", "no"]:
        raise ValueError("mpv loop setting changed")
    if not isinstance(data["samples"], dict) or data["samples"].keys() != LAYOUTS.keys():
        raise ValueError("missing or unexpected media")
    verify_samples(data["samples"])
    if not isinstance(data["handoffs"], list) or len(data["handoffs"]) != REPEATS:
        raise ValueError("missing repeated native to mpv handoff")
    for sample in data["handoffs"]:
        if not isinstance(sample, dict) or sample.keys() != set(HANDOFF):
            raise ValueError("wrong handoff sample")
        verify_samples(sample)


def verify_samples(samples):
    for name, rows in samples.items():
        layouts = LAYOUTS[name]
        expected_native = name != "panorama.bmp"
        if not isinstance(rows, list) or not 2 <= len(rows) <= 64:
            raise ValueError(f"missing or excessive captures for {name}")
        if name in MOTION:
            sequence = (1, 2, 2, 3, 4)
        else:
            sequence = (0,) * len(rows)
            layouts = (None,) * (len(rows) - 2) + layouts
        previous = -1
        load_ms = None
        fields = {"frame", "paused", "ms", "open_ms", "rgb", "native"}
        if name in MOTION:
            fields.add("frame_ms")
        for row, index, layout in zip(rows, sequence, layouts, strict=True):
            if (not isinstance(row, dict) or set(row) != fields
                    or row["native"] is not expected_native
                    or type(row["frame"]) is not int or row["frame"] != index
                    or row["paused"] is not (index == 2)
                    or type(row["ms"]) is not int or not previous < row["ms"] <= 60_000
                    or type(row["open_ms"]) is not int or row["open_ms"] < row["ms"]):
                raise ValueError(f"wrong playback state for {name}")
            if name in MOTION and (type(row["frame_ms"]) is not int
                                   or not max(previous, 0) <= row["frame_ms"] <= row["ms"]):
                raise ValueError(f"invalid frame observation time for {name}")
            # Both clocks end on the same screenshot. Allow millisecond rounding.
            if load_ms is None:
                load_ms = row["open_ms"] - row["ms"]
            elif abs(row["open_ms"] - row["ms"] - load_ms) > 1:
                raise ValueError(f"inconsistent open time for {name}")
            previous = row["ms"]
            if layout is None:
                verify_outgoing(row["rgb"], name)
            else:
                verify_pixels(row["rgb"], layout, f"{name} frame {index}")
        start = 1 if name in MOTION else len(rows) - 2
        if name in STILLS and rows[start]["ms"] > PRESENTATION_LIMIT_MS:
            raise ValueError(f"late still after media load for {name}")
        if rows[start + 1]["ms"] - rows[start]["ms"] < PAUSE_MS:
            raise ValueError(f"insufficient observation of stationary pixels for {name}")
        if name in MOTION:
            held = rows[-1]["frame_ms"] - rows[-2]["frame_ms"]
            if held < HOLDS[-1] // 2:
                raise ValueError(f"did not observe the last frame's delay for {name} ({held} ms)")


def foreground_transitions(s, path, rows):
    shortcut = f"{UI['MOD']}-shift-n"
    start = time.monotonic()

    def record(phase, reached):
        state = wait(lambda: interaction(s), reached, f"foreground GIF {phase}")
        check(state["photo_native"] and state["photo_animated"]
              and state["media_ready"] != state["photo_open_failed"], f"lost GIF during {phase}")
        match = reply(s, f"photo-path-matches {path}")
        check(match in ("true", "false"), "missing path identity check")
        rows[phase] = dict(frame=state["photo_animation_frame"], generation=state["photo_generation"],
                           ms=round((time.monotonic() - start) * 1000), paused=state["photo_animation_paused"],
                           private=state["privacy"], covered=state["photo_open_failed"],
                           match=match == "true")

    def advanced(phase):
        return lambda row: row["photo_animation_frame"] > rows[phase]["frame"]

    # Both privacy edges clear history previews. Neither may reopen the file,
    # expose its name in private mode or reset a paused foreground decoder.
    key(s, "space")
    record("pause", lambda r: r["photo_animation_paused"])
    key(s, shortcut)
    record("private", lambda r: r["privacy"])
    time.sleep(PAUSE_MS / 1000)
    key(s, shortcut)
    record("public", lambda r: not r["privacy"])
    key(s, "space")
    record("playing", advanced("public"))

    # A missing movie advances the load generation but keeps the previous view.
    s.send(f"open {path.with_name('missing.mp4')}")
    record("missing", lambda r: r["photo_generation"] > rows["playing"]["generation"] and r["media_ready"])
    record("continued", advanced("missing"))

    # A failed photo covers the current GIF. Once dismissed the same
    # animation should wake up, with no frame production while it was hidden.
    s.send(f"open {path.with_name('missing.png')}")
    record("covered", lambda r: r["photo_open_failed"])
    time.sleep(PAUSE_MS / 1000)
    record("held", lambda _: True)
    key(s, shortcut)
    record("revealed", advanced("held"))
    key(s, shortcut)
    record("resumed", advanced("revealed"))
    key(s, "space")
    record("final", lambda r: r["photo_animation_paused"])


def observe(s, path, foreground):
    animated = path.name in MOTION
    previous = interaction(s)["photo_generation"]
    opened = time.monotonic()
    s.send(f"open {path}")
    first = PIPELINE["at"](s, path, after=previous, native=True if animated else None)
    generation = first["photo_generation"]
    native = first["photo_native"]
    start = time.monotonic()
    shots = []

    def state():
        current = interaction(s)
        check(current["photo_generation"] == generation and current["media_ready"], "media changed during sample")
        check(current["photo_native"] is native, f"display backend changed for {path.name}")
        check(current["photo_animated"] is animated, f"wrong animation detection for {path.name}")
        return current["photo_animation_frame"], current["photo_animation_paused"]

    def reach(ordinal, paused=False):
        current = wait(state, lambda row: row[0] >= ordinal, f"{path.name} frame {ordinal}")
        check(current == (ordinal, paused), f"{path.name} wanted frame {ordinal} paused={paused}, got {current}")

    def capture(ordinal, paused=False):
        reach(ordinal, paused)
        # Time the frame transition before the compositor wait and screenshot.
        # Subtracting screenshot completion times includes the difference in
        # readback latency and can make a full last frame look too short.
        observed = time.monotonic()
        # The DComp and Core Animation commits are asynchronous. Anchor the
        # screenshot between two observations of the same displayed frame.
        if animated:
            time.sleep(0.08)
        line = reply(s, "state")
        rect, width = video_rect(line), window_width(line)
        check(rect and min(rect[2:]) > 0 and width and width > 0, "missing video viewport")
        frame, frozen = state()
        check((frame, frozen) == (ordinal, paused), "missed animation frame before capture")
        destination = s.private_dir / f"{path.name}-{len(shots)}.png"
        destination.unlink(missing_ok=True)
        started = time.monotonic()
        check(s.snap(destination), "could not capture animation window")
        captured = time.monotonic()
        elapsed = round((captured - start) * 1000)
        duration = round((captured - started) * 1000)
        after = state()
        check(after == (frame, frozen),
              f"{path.name} advanced from {(frame, frozen)} to {after} during {duration} ms capture")
        row = dict(frame=frame, paused=frozen, ms=elapsed,
                   open_ms=round((captured - opened) * 1000), native=native)
        if animated:
            row["frame_ms"] = round((observed - start) * 1000)
        shots.append((destination, rect, width, row))

    def read_pixels(shot):
        screenshot, (x, y, w, h), width, row = shot
        image = capture_srgb(screenshot, UI["ui"])
        scale = image.width / width
        row["rgb"] = [list(pixel(image, (x + w / 2) * scale + dx, (y + h / 2) * scale))
                      for dx in (-24, 24)]
        return row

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
        if path.name == "motion.gif":
            foreground_transitions(s, path, foreground)
            generation = foreground["final"]["generation"]
            capture(foreground["final"]["frame"], True)
    else:
        # The session can be ready while GPUI's most recent scene is still
        # the loading cover. Require this generation's exposed scene first.
        backend = "native" if native else "mpv"
        wait(lambda: interaction(s)["photo_viewport_scene"], lambda v: v == [generation, True],
             f"exposed scene for {path.name} ({backend}, generation {generation})", timeout=PRESENTATION_LIMIT_MS / 1000)
        print(f"{path.name} {backend} scene exposed at +{round((time.monotonic() - start) * 1000)} ms", flush=True)
        samples = []

        def presented():
            capture(0)
            row = read_pixels(shots[-1])
            samples.append(row)
            print(f"{path.name} at +{row['open_ms']} ms from open, +{row['ms']} ms after load, pixels {row['rgb']}", flush=True)
            try:
                verify_pixels(row["rgb"], LAYOUTS[path.name][0], path.name)
            except ValueError:
                verify_outgoing(row["rgb"], path.name)
                return False
            return True

        wait(presented, bool, f"visible {path.name}", timeout=PRESENTATION_LIMIT_MS / 1000)
        if path.name == "panorama.bmp":
            size = tuple(s.get_prop(f"video-out-params/{axis}") for axis in ("w", "h"))
            check(size == ("8192", "128"), f"unexpected mpv panorama output {size}")
        time.sleep(PAUSE_MS / 1000)
        capture(0)
        return [*samples, read_pixels(shots[-1])]

    # Decode animation screenshots after timing. The standard-library reader
    # may take longer than a frame on a high-DPI display.
    samples = [read_pixels(shot) for shot in shots]
    if path.name == "motion.gif":
        foreground["pixels"] = samples.pop()["rgb"]
    return samples


def exercise(binary, album):
    profile = tempfile.TemporaryDirectory(prefix="iris-animation-profile-")
    with profile, UI["IrisHarnessSession"](binary, timeout=30, profile=profile) as s:
        reply(s, "focus-window 0")
        before = s.get_prop("loop-file")
        foreground = {}
        samples = {name: observe(s, album / name, foreground) for name in (*MOTION, *STILLS)}
        handoffs = [{name: observe(s, album / name, foreground) for name in HANDOFF}
                    for _ in range(REPEATS)]
        result = {"samples": samples, "handoffs": handoffs,
                  "loop_file": [before, s.get_prop("loop-file")], "foreground": foreground}
        UI["close_last_window"](s, "photo-animation")
        return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, type=Path)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--allow-desktop-capture", action="store_true")
    args = parser.parse_args()
    try:
        UI["require_frozen_checkout"]("test-photo-animation.py")
    except ValueError as error:
        parser.error(str(error))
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
    print("Verified GIF, APNG, animated WebP, privacy and failed opens, pause, resume, loop, stills and mpv mode.")


if __name__ == "__main__":
    main()
