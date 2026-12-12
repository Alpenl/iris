#!/usr/bin/env python3
"""Drive photo navigation, GPUI controls and real mpv scaling in a disposable profile."""

import argparse
import json
import math
import os
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import tempfile

from run_evidence import record_run

ROOT = Path(__file__).resolve().parents[1]
UI = runpy.run_path(str(ROOT / "scripts/test-window-interactions.py"))
check, key, wait, interaction, reply = (UI[k] for k in ("check", "key", "wait", "interaction", "reply"))
SCALES = {"menu": 2, "resized": 2, "double_click": 1, "tiny": 1, "panorama": 1}
ORIGINAL = (3600, 2400)


def anchor_error_source_px(sample):
    """Largest X/Y displacement of the source pixel under the cursor, from centered fit to 1:1."""
    viewport, click, pan = (sample[k] for k in ("viewport", "click", "pan"))
    for pair in (viewport, click, pan):
        if (not isinstance(pair, list) or len(pair) != 2
                or not all(type(v) in (int, float) and math.isfinite(v) for v in pair)):
            raise ValueError("invalid double-click coordinates")
    if min(viewport) < 1 or sample["zoom"] <= 0:
        raise ValueError("expected a zoom in from fit")
    # GPUI uses logical window units. Each mpv surface dimension can round
    # by one physical pixel, but both axes must share the same backing scale.
    sw, sh = sample["surface"]
    if abs(sw * viewport[1] - sh * viewport[0]) > sum(viewport):
        raise ValueError("viewport does not match mpv surface")
    fit = min(viewport[0] / ORIGINAL[0], viewport[1] / ORIGINAL[1])
    factor = 2 ** sample["zoom"]
    errors = []
    for extent, point, shift, pixels in zip(viewport, click, pan, ORIGINAL, strict=True):
        before = (point - extent / 2) / fit
        # Both axes must miss by more than our tolerance if pan is broken.
        if not (0 < point < extent and abs(before) < pixels / 2
                and abs(before - before / factor) > 1 and 0 < abs(shift) < 0.5):
            raise ValueError("expected a two-axis off-center click inside the fitted image")
        after = before / factor - shift * pixels
        errors.append(abs(after - before))
    return max(errors)


def verify_observations(data):
    """Recheck the raw mpv readings independently of the toolbar label."""
    if data["navigation"] != ["03.png", "01.png", "02.mp4", "01.png", "03.png"]:
        raise ValueError("unexpected photo, mixed-media or slideshow sequence")
    if type(data["thumbnails"]) is not int or data["thumbnails"] < 11:
        raise ValueError("not enough thumbnails for the first window")
    if data["menu"]["surface"] == data["resized"]["surface"]:
        raise ValueError("did not observe a resize")
    for name, expected in SCALES.items():
        sample = data[name]
        width, height = sample["surface"]
        zoom = sample["zoom"]
        if (type(width) is not int or type(height) is not int or min(width, height) <= 0
                or type(zoom) not in (float, int) or not math.isfinite(zoom) or abs(zoom) > 20):
            raise ValueError(f"invalid geometry for {name}")
        w, h = {"tiny": (32, 32), "panorama": (400, 40000)}.get(name, ORIGINAL)
        measured = min(width / w, height / h) * 2 ** zoom
        if sample["label"] != f"{expected * 100}%" or not math.isclose(measured, expected, rel_tol=0.002):
            raise ValueError(f"incorrect physical scale for {name}")
    error = anchor_error_source_px(data["double_click"])
    summary = data["anchor_error_px"]
    if not (data["anchor_error_unit"] == "source_px" and type(summary) in (int, float)
            and 0 <= summary <= 1 and error <= 1 and math.isclose(error, summary, abs_tol=1e-9)):
        raise ValueError(f"double-click drift of {error} source pixels disagrees with summary or exceeds 1")
    if not (type(data["preview_height"]) is int and 0 < data["preview_height"] < 40000):
        raise ValueError("oversized image did not exercise downscaling")


def exercise(s, folder, panorama):
    def opened(path):
        def at_target():
            current = s.get_prop("path")
            return bool(current and Path(current).resolve() == path)
        wait(at_target, bool, "expected media")
        return path.name

    def sample(name, size):
        def read():
            width, height = (int(s.get_prop(f"osd-{axis}") or 0) for axis in ("width", "height"))
            zoom = float(s.get_prop("video-zoom") or "nan")
            label = interaction(s)["photo_zoom_label"]
            return {"surface": [width, height], "zoom": zoom, "label": label}

        def at_scale(row):
            w, h = row["surface"]
            scale = min(w / size[0], h / size[1]) * 2 ** row["zoom"]
            return (row["label"] == f"{SCALES[name] * 100}%"
                    and math.isclose(scale, SCALES[name], rel_tol=0.002))

        return wait(read, at_scale, name)

    def dock():
        UI["reveal_dock"](s)
        return wait(lambda: interaction(s), lambda d: d["photo_zoom"] and d["filmstrip"], "photo dock")

    def pan():
        return [float(s.get_prop(f"video-pan-{axis}") or "nan") for axis in "xy"]

    def fit():
        wait(lambda: [float(s.get_prop("video-zoom") or "nan"), *pan()],
             lambda values: all(abs(v) < 1e-6 for v in values), "centered fit")

    a, b, c = [folder / f for f in ("01.png", "02.mp4", "03.png")]
    s.open_and_wait(a)
    reply(s, "focus-window 0")
    s.resize(960, 680)
    d = dock()
    thumbs = wait(lambda: interaction(s)["photo_thumbnails"], lambda n: n >= 11, "edge thumbnails")
    UI["click"](s, d["photo_zoom"])
    wait(lambda: reply(s, "state"), lambda t: "popover=Some(PhotoZoom)" in t, "zoom menu")
    for stroke in ("home", "down", "down", "down", "down", "enter"):
        key(s, stroke)
    observed = {"menu": sample("menu", ORIGINAL), "thumbnails": thumbs}
    s.resize(710, 544)
    observed["resized"] = sample("resized", ORIGINAL)
    bounds = dock()["photo_zoom"]
    reply(s, f"right-click {bounds['x'] + bounds['w'] / 2} {bounds['y'] + bounds['h'] / 2}")
    fit()

    # Align to physical pixels even at 125%, 150% and 175% Windows scaling.
    rect = re.search(r"video_rect=Some\((\[[^\]]+])\)", reply(s, "state"))
    check(rect, "missing viewport")
    x, y, w, h = json.loads(rect.group(1))
    cx, cy = 4 * round((x + w * 5 / 8) / 4), 4 * round((y + h * 3 / 8) / 4)
    reply(s, f"double-click {cx} {cy}")
    full = sample("double_click", ORIGINAL)
    full.update(viewport=[w, h], click=[cx - x, cy - y],
                pan=wait(pan, lambda values: all(0 < abs(v) < 0.5 for v in values), "two-axis mpv pan"))
    observed["double_click"] = full
    observed["anchor_error_unit"] = "source_px"
    observed["anchor_error_px"] = anchor_error_source_px(full)
    key(s, "0")
    fit()
    reply(s, f"right-click {x + w / 2} {y + h / 2}")
    wait(s.query_ui_line, lambda t: "ctx_menu=true" in t, "photo context menu")
    key(s, "escape")
    wait(s.query_ui_line, lambda t: "ctx_menu=false" in t, "close photo context menu")
    key(s, "g")
    wait(s.query_ui_line, lambda t: "filmstrip=false" in t, "hide filmstrip")
    key(s, "g")
    dock()

    sequence = []
    for stroke, destination in (("right", c), ("left", a), ("pagedown", b), ("pageup", a)):
        key(s, stroke)
        sequence.append(opened(destination))
    wait(lambda: interaction(s), lambda d: d["photo_zoom_label"] is not None, "photo controls")
    key(s, "p")
    wait(lambda: interaction(s)["slideshow"], bool, "start slideshow")
    wait(lambda: Path(s.get_prop("path") or "").name, lambda n: n != a.name and n, "next slide", timeout=9)
    sequence.append(opened(c))
    key(s, "p")
    check(not interaction(s)["slideshow"], "slideshow remained active")
    observed["navigation"] = sequence

    for name, path, size in (("tiny", folder / "15.png", (32, 32)),
                             ("panorama", panorama, (400, 40000))):
        s.open_and_wait(path)
        wait(lambda: s.get_prop("video-params/h"), lambda v: v == str(size[1]), "new photo dimensions")
        key(s, "space")
        observed[name] = sample(name, size)
    observed["preview_height"] = int(s.get_prop("video-out-params/dh"))
    key(s, "g")
    check("filmstrip=true" in s.query_ui_line(), "single photo changed the global strip preference")
    return observed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--release", action="store_true", help="record a release devtools build")
    parser.add_argument("--ffmpeg", default="ffmpeg")
    args = parser.parse_args()
    for name in list(os.environ):
        if name.startswith("IRIS_"):
            os.environ.pop(name)
    result = ROOT / "target/v2-contracts/photo-mode.json"
    binary = args.bin.resolve()
    with (tempfile.TemporaryDirectory(prefix="iris-photos-") as tmp,
          record_run(ROOT, {"photo-mode": result}, "release" if args.release else "debug") as run):
        executable = run.watch(binary)
        ffmpeg = Path(shutil.which(args.ffmpeg) or args.ffmpeg).resolve()
        fixtures = {"ffmpeg": run.watch(ffmpeg)}
        album = Path(tmp).resolve() / "Album 测试"
        png = UI["ui"]["write_synthetic_test_png"]
        png(album / "01.png", *ORIGINAL)
        subprocess.run([ffmpeg, "-v", "error", "-nostdin", "-f", "lavfi", "-i",
                        "color=c=blue:s=320x180:r=6:d=15", "-an", "-c:v", "mpeg4", album / "02.mp4"],
                       check=True)
        for i in range(3, 15):
            png(album / f"{i:02d}.png", i * 60, (20 - i) * 44)
        png(album / "15.png", 32, 32)
        panorama = png(album.parent / "Solo" / "long.png", 400, 40000)
        paths = [*album.iterdir(), panorama]
        fixtures.update((p.name, run.watch(p)) for p in paths)
        with UI["IrisHarnessSession"](binary, timeout=15) as session:
            observed = exercise(session, album, panorama)
        check(set(album.iterdir()) | set(panorama.parent.iterdir()) == set(paths), "media directory changed")
        verify_observations(observed)
        run.passed("photo-mode", {"observations": observed, "fixtures": fixtures,
                                  "executable_sha256": executable}, executable, fixtures)
    print(json.dumps(observed, indent=2))


if __name__ == "__main__":
    main()
