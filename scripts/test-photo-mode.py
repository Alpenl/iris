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


def verify_observations(data):
    """Recheck the raw mpv readings independently of the toolbar label."""
    if data["navigation"] != ["03.png", "01.png", "02.mp4", "01.png", "03.png"]:
        raise ValueError("unexpected photo, mixed-media or slideshow sequence")
    if type(data["thumbnails"]) is not int or data["thumbnails"] < 11:
        raise ValueError("not enough thumbnails for the first window")
    if not (type(data["anchor_error_px"]) in (float, int) and 0 <= data["anchor_error_px"] <= 1):
        raise ValueError("double-click lost its source pixel")
    if data["menu"]["surface"] == data["resized"]["surface"]:
        raise ValueError("did not observe a resize")
    for name, expected in SCALES.items():
        sample = data[name]
        width, height = sample["surface"]
        zoom = sample["zoom"]
        if (type(width) is not int or type(height) is not int or min(width, height) <= 0
                or type(zoom) not in (float, int) or not math.isfinite(zoom) or abs(zoom) > 20):
            raise ValueError(f"invalid geometry for {name}")
        w, h = {"tiny": (32, 32), "panorama": (400, 40000)}.get(name, (3600, 2400))
        measured = min(width / w, height / h) * 2 ** zoom
        if sample["label"] != f"{expected * 100}%" or not math.isclose(measured, expected, rel_tol=0.002):
            raise ValueError(f"incorrect physical scale for {name}")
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
            zoom = float(s.get_prop("video-zoom") or 0)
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

    def fit():
        wait(lambda: s.get_prop("video-zoom"), lambda z: z is not None and abs(float(z)) < 1e-6, "fit")

    a, b, c = [folder / f for f in ("01.png", "02.mp4", "03.png")]
    original = (3600, 2400)
    s.open_and_wait(a)
    reply(s, "focus-window 0")
    s.resize(960, 680)
    d = dock()
    thumbs = wait(lambda: interaction(s)["photo_thumbnails"], lambda n: n >= 11, "edge thumbnails")
    UI["click"](s, d["photo_zoom"])
    wait(lambda: reply(s, "state"), lambda t: "popover=Some(PhotoZoom)" in t, "zoom menu")
    for stroke in ("home", "down", "down", "down", "down", "enter"):
        key(s, stroke)
    observed = {"menu": sample("menu", original), "thumbnails": thumbs}
    s.resize(710, 544)
    observed["resized"] = sample("resized", original)
    bounds = dock()["photo_zoom"]
    reply(s, f"right-click {bounds['x'] + bounds['w'] / 2} {bounds['y'] + bounds['h'] / 2}")
    fit()

    # The source point at 5/8 of the window must remain beneath that cursor.
    rect = re.search(r"video_rect=Some\((\[[^\]]+])\)", reply(s, "state"))
    check(rect, "missing viewport")
    x, y, w, h = json.loads(rect.group(1))
    offset, fitted = w / 8, min(w, h * original[0] / original[1])
    reply(s, f"double-click {x + w / 2 + offset} {y + h / 2}")
    full = sample("double_click", original)
    observed["double_click"] = full
    pan = float(s.get_prop("video-pan-x"))
    anchor = offset / (fitted * 2 ** full["zoom"]) - pan
    observed["anchor_error_px"] = abs(anchor - offset / fitted) * original[0]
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
        png(album / "01.png", 3600, 2400)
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
