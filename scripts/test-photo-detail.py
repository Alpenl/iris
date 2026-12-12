#!/usr/bin/env python3
"""Check centered 1:1 detail in fresh mpv and native photo windows.

Times from the actual-size key include IPC and sampling. The ready time
tracks the application's 100% state with no pending decode. The visible
time bounds the first confirmed window capture, not physical scanout.
"""

import argparse
import math
import os
from pathlib import Path
import runpy
import tempfile
import time

from bench_photo import elapsed, path_matches, prepare_window
import photo_frames as frames
from run_evidence import record_run

ROOT = Path(__file__).resolve().parents[1]
PIPELINE = runpy.run_path(str(ROOT / "scripts/test-photo-pipeline.py"))
UI = PIPELINE["UI"]
SOURCE = (4096, 3072)
TIMEOUT = 20
MARKERS = ((-80, -80), (80, -80), (-80, 80), (80, 80))
# Single-pixel bars with two phase changes. A repeating grating alone would
# also match a displacement by any even number of pixels.
PATTERN = "01" * 12 + "10" * 8 + "01" * 12


def write_fixture(path, size=SOURCE):
    w, h = size
    rows = [b"".join(bytes(frames.SWATCHES[k]) * (w // 2) for k in pair) for pair in ("RG", "BY")]
    pixels = bytearray(rows[0] * (h // 2) + rows[1] * (h // 2))

    def paint(x, y, width, height, color):
        for dy in range(height):
            start = ((h // 2 + y + dy) * w + w // 2 + x) * 3
            pixels[start:start + width * 3] = bytes(color) * width

    for (x, y), key in zip(MARKERS, "YBGR", strict=True):
        paint(x - 2, y - 2, 5, 5, frames.SWATCHES[key])
    for i, bit in enumerate(PATTERN, -32):
        paint(i, -56, 1, 12, [255 * int(bit)] * 3)
        paint(44, i, 12, 1, [255 * (1 - int(bit))] * 3)
    path.write_bytes(UI["ui"]["encode_rgb_png"](w, h, pixels))


def detail(image, rect, window_width):
    """Read physical pixels relative to the viewport center, without resampling."""
    x, y, w, h = rect
    scale = image.width / window_width
    cx, cy = round((x + w / 2) * scale), round((y + h / 2) * scale)

    def rgb(dx, dy):
        return list(frames.pixel(image, cx + dx, cy + dy))

    return dict(colors=[rgb(*point) for point in MARKERS],
                horizontal=[sum(rgb(i, -50)) // 3 for i in range(-33, 33)],
                vertical=[sum(rgb(50, i)) // 3 for i in range(-33, 33)])


def samples(values, n):
    return isinstance(values, list) and len(values) == n and all(type(v) is int and 0 <= v <= 255 for v in values)


def resolved(line, white):
    if not samples(line, 66):
        return False
    # Allow one physical pixel for window/surface rounding. Every expected
    # light bar must still be at least 80 gray levels above every dark bar.
    for offset in range(3):
        light = [line[offset + i] for i, bit in enumerate(PATTERN) if bit == white]
        dark = [line[offset + i] for i, bit in enumerate(PATTERN) if bit != white]
        if min(light) - max(dark) >= 80:
            return True
    return False


def matches(frame, actual):
    colors = frame["colors"]
    return (isinstance(colors, list) and len(colors) == 4 and all(samples(c, 3) for c in colors)
            and frames.layout_matches(dict(zip(frames.CORNERS, colors)), "YBGR" if actual else "RGBY")
            and (not actual or (resolved(frame["horizontal"], "1") and resolved(frame["vertical"], "0"))))


def verify_observations(data):
    if set(data) != {"mpv", "native"}:
        raise ValueError("both photo backends are required")
    for name, row in data.items():
        native = name == "native"
        times = (row["ack_ms"], row["ready_upper_ms"], row["visible_upper_ms"])
        if (not all(type(t) in (int, float) and math.isfinite(t) for t in times)
                or not 0 < times[0] <= times[1] <= times[2] <= TIMEOUT * 1000):
            raise ValueError("invalid actual-size timing")
        for actual, frame in ((False, row["fit"]), (True, row["actual"])):
            expected = ("full" if actual else "fit") if native else "fallback"
            if (frame["native"] is not native or frame["stage"] != expected
                    or frame["ready"] is not True or frame["upgrading"] is not False
                    or frame["path_match"] is not True or frame["source"] != list(SOURCE)
                    or any(type(v) is not int for v in (*frame["source"], *frame["output"]))):
                raise ValueError(f"unexpected {name} image or decode stage")
            w, h = frame["output"]
            if native and not actual:
                if not (0 < w < SOURCE[0] and 0 < h < SOURCE[1]
                        and abs(w * SOURCE[1] - h * SOURCE[0]) <= max(SOURCE)):
                    raise ValueError("native fit did not use a reduced decode")
            elif frame["output"] != list(SOURCE):
                raise ValueError("full-resolution decode missing")
            sw, sh = frame["surface"]
            zoom, px, py = frame["view"]
            if (not all(type(v) in (float, int) and math.isfinite(v) for v in (sw, sh, zoom, px, py))
                    or min(sw, sh) < 170 or not 0 <= zoom <= 20 or px != 0 or py != 0):
                raise ValueError("invalid centered image geometry")
            fit = min(sw / SOURCE[0], sh / SOURCE[1])
            if fit >= 1 or (not actual and zoom != 0) or (actual and (
                    frame["label"] != "100%" or not math.isclose(fit * 2 ** zoom, 1, rel_tol=0.002))):
                raise ValueError("incorrect physical pixel scale")
            if not matches(frame, actual):
                raise ValueError(f"wrong {name} center registration or unresolved detail")


def observe(s, path, native, timing, start=None):
    actual = start is not None
    snapshot = s.private_dir / "photo-detail.png"

    def capture():
        state = UI["interaction"](s)
        if not state["media_ready"] or state["photo_upgrading"]:
            return None
        if actual:
            if state["photo_zoom_label"] != "100%" or (native and state["photo_stage"] != "full"):
                return None
            timing.setdefault("ready_upper_ms", elapsed(start))
        line = UI["reply"](s, "state")
        rect, width = frames.video_rect(line), frames.window_width(line)
        if not rect or not width or min(rect[2:]) <= 0:
            return None
        snapshot.unlink(missing_ok=True)
        UI["check"](s.snap(snapshot), "could not capture the detail card")
        captured_ms = elapsed(start) if actual else None
        image = UI["ui"]["load_image_rgb"](snapshot)
        if actual:
            frame = dict(detail(image, rect, width), captured_ms=captured_ms)
        else:
            colors = frames.quadrants(image, rect, width)
            frame = dict(colors=[list(colors[k]) for k in frames.CORNERS])
        frame.update(native=state["photo_native"], stage=state["photo_stage"], ready=state["media_ready"],
                     upgrading=state["photo_upgrading"], label=state["photo_zoom_label"],
                     view=state["photo_view"], surface=[v * image.width / width for v in rect[2:]],
                     source=state["photo_source_size"], output=state["photo_output_size"])
        return frame

    frame = UI["wait"](capture, lambda f: f and matches(f, actual),
                       "1:1 detail" if actual else "fitted corners", timeout=TIMEOUT)
    # All synchronous mpv reads happen outside the timed section.
    if actual:
        timing["visible_upper_ms"] = frame.pop("captured_ms")
    frame["path_match"] = path_matches(s, path, {"photo_native": frame["native"]})
    if not native:
        frame["source"] = [int(s.get_prop("video-params/" + a)) for a in ("w", "h")]
        frame["output"] = [int(s.get_prop("video-out-params/" + a)) for a in ("dw", "dh")]
        frame["surface"] = [int(s.get_prop("osd-" + a)) for a in ("width", "height")]
        frame["view"] = [float(s.get_prop("video-" + k)) for k in ("zoom", "pan-x", "pan-y")]
    return frame


def exercise(binary, path, native):
    profile = tempfile.TemporaryDirectory(prefix="iris-detail-profile-")
    with profile, UI["IrisHarnessSession"](binary, profile=profile, timeout=TIMEOUT, native_photos=native) as s:
        prepare_window(s, {})
        PIPELINE["opened"](s, path, native=native)
        row = {}
        row["fit"] = observe(s, path, native, row)
        start = time.perf_counter()
        UI["key"](s, "space")
        row["ack_ms"] = elapsed(start)
        row["actual"] = observe(s, path, native, row, start)
        return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, type=Path)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--allow-desktop-capture", action="store_true")
    args = parser.parse_args()
    if os.name == "nt" and not args.allow_desktop_capture:
        parser.error("Windows requires --allow-desktop-capture on a dedicated unobstructed desktop.")
    result = ROOT / "target/v2-contracts/photo-detail.json"
    binary = args.bin.resolve()
    with (tempfile.TemporaryDirectory(prefix="iris-detail-") as folder,
          record_run(ROOT, {"photo-detail": result}, "release" if args.release else "debug") as run):
        exe = run.watch(binary)
        path = Path(folder).resolve() / "detail.png"
        write_fixture(path)
        fixtures = {path.name: run.watch(path)}
        data = {name: exercise(binary, path, name == "native") for name in ("mpv", "native")}
        verify_observations(data)
        run.passed("photo-detail", dict(executable_sha256=exe, fixtures=fixtures, observations=data), exe, fixtures)
    for name, row in data.items():
        print(f"{name} centered 1:1 detail observed within {row['visible_upper_ms']:.2f} ms of key dispatch.")


if __name__ == "__main__":
    main()
