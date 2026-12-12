#!/usr/bin/env python3
"""Drive the real contact sheet on synthetic cards in a disposable user profile."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import runpy
import tempfile
import time

import photo_frames as frames
from run_evidence import record_run

ROOT = Path(__file__).resolve().parents[1]
PIPE = runpy.run_path(str(ROOT / "scripts/test-photo-pipeline.py"))
UI = PIPE["UI"]
check, click, interaction, key, reply, wait = (UI[k] for k in ("check", "click", "interaction", "key", "reply", "wait"))
COUNT = 2048


def colors(index):
    # Four octal digits encoded as RGB corners.
    return [[224 if (index >> (digit * 3 + channel)) & 1 else 32 for channel in range(3)] for digit in range(4)]


def create_cards(album):
    album.mkdir()
    photos = []
    for i in range(COUNT):
        path = album / f"frame-{i:04}.png"
        tl, tr, bl, br = (bytes(pixel) for pixel in colors(i))
        pixels = (tl * 64 + tr * 64) * 48 + (bl * 64 + br * 64) * 48
        path.write_bytes(UI["ui"]["encode_rgb_png"](128, 96, pixels))
        photos.append(path)
    (album / "non-photo.mp4").write_bytes(b"not an image")
    return photos


def inventory(album):
    return {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in sorted(album.iterdir())}


def visible(s, index):
    snapshot = s.private_dir / "gallery-frame.png"

    def read():
        state = reply(s, "state")
        rect, width = frames.video_rect(state), frames.window_width(state)
        if not (rect and min(rect[2:]) > 0 and width):
            return None
        snapshot.unlink(missing_ok=True)
        check(s.snap(snapshot), "could not capture the test window")
        image = frames.capture_srgb(snapshot, UI["ui"])
        samples = frames.quadrants(image, rect, width)
        return [list(samples[k]) for k in frames.CORNERS]

    return wait(read, lambda pixels: pixels and matches(pixels, index), f"card #{index} in the viewer", timeout=8)


def matches(pixels, index):
    return (isinstance(pixels, list) and len(pixels) == 4
            and all(isinstance(p, list) and len(p) == 3
                    and all(type(v) is int and 0 <= v <= 255 and abs(v - e) < 24 for v, e in zip(p, expect))
                    for p, expect in zip(pixels, colors(index))))


def exercise(s, photos):
    observations = {"views": [], "frames": [], "inflight": 0}
    reply(s, "focus-window 0")
    s.resize(970, 690)
    PIPE["opened"](s, photos[0])

    def read():
        state = json.loads(reply(s, "gallery"))
        observations["inflight"] = max(observations["inflight"], state["inflight"])
        return state

    def settled(count=COUNT, cursor=None, *, resized_from=None):
        def ready(g):
            if resized_from is not None and resized_from == g["columns"]:
                return False
            # The key event can move the cursor before GPUI scrolls the row.
            # Wait until the entire focused card fits on the painted page.
            if count and g["columns"]:
                y = g["offset"] + (g["cursor"] // g["columns"]) * g["row_height"]
                if y < -0.5 or y + g["row_height"] > g["bounds"][3] + 0.5:
                    return False
            return (g["open"] and not g["filmstrip"] and g["count"] == count
                    and (cursor is None or g["cursor"] == cursor)
                    and not g["needed"] and not g["inflight"] and g["loaded"] == g["end"] - g["first"]
                    and (count == 0 or g["first"] <= g["cursor"] < g["end"]))
        grid = wait(read, ready, f"{count} gallery cards and visible cursor {cursor}", timeout=15)
        observations["views"].append(grid)
        return grid

    def press(name):
        def controls():
            group = interaction(s)["photo_culling"]
            return group["controls"].get(name) if group else None
        click(s, wait(controls, bool, f"visible {name}"))

    def point(g, index):
        x, y, w, h = g["bounds"]
        row, col = divmod(index, g["columns"])
        y_local = g["offset"] + (row + 0.4) * g["row_height"]
        check(0 < y_local < h, "card is not on screen")
        return f"{x + (col + 0.5) * w / g['columns']:.2f} {y + y_local:.2f}"

    def opened(index):
        wait(read, lambda g: not g["open"], "gallery closed")
        PIPE["at"](s, photos[index])
        observations["frames"].append({"index": index, "pixels": visible(s, index)})

    start = time.perf_counter()
    key(s, "shift-g")
    first = settled(cursor=0)
    observations["first_ms"] = round((time.perf_counter() - start) * 1000, 2)
    reply(s, f"click {point(first, 1)}")
    settled(cursor=1)
    s.send_key("5")
    check(reply(s, f"photo-path-matches {photos[0]}") == "true", "selection changed the viewer")
    key(s, "right")
    right = settled(cursor=2)
    x, y, w, h = right["bounds"]
    check(reply(s, f"wheel {x+w/2:.1f} {y+h/2:.1f} -16") == "ok", "wheel not delivered")
    scrolled = wait(read, lambda g: g["first"] > right["cursor"] and not g["needed"]
                    and not g["inflight"] and g["loaded"] == g["end"] - g["first"],
                    "wheel moved and loaded the next rows", timeout=15)
    # Scrolling alone does not move the keyboard cursor. Select a complete
    # row and verify that repainting it reuses the visible thumbnails.
    index = scrolled["first"] + scrolled["columns"]
    reply(s, f"click {point(scrolled, index)}")
    picked = settled(cursor=index)
    observations["wheel"] = scrolled
    key(s, "enter")
    opened(picked["cursor"])
    key(s, "escape")
    settled(cursor=picked["cursor"])
    key(s, "end")
    settled(cursor=COUNT - 1)
    key(s, "pageup")
    page = settled()
    key(s, "enter")
    opened(page["cursor"])
    key(s, "escape")
    back = settled(cursor=page["cursor"])
    index = (back["first"] // back["columns"] + 1) * back["columns"]
    reply(s, f"double-click {point(back, index)}")
    opened(index)
    key(s, "escape")
    settled(cursor=index)
    s.resize(690, 630)
    settled(cursor=index, resized_from=back["columns"])
    press("gallery-filter-0")
    press("rating-filter-6")  # exactly five stars
    settled(1)
    press("rating-filter-5")  # exactly four stars
    settled(0)
    press("clear-filter-0")
    settled()
    key(s, "escape")
    wait(read, lambda g: not g["filters"], "filter panel closed")
    key(s, "home")
    settled(cursor=0)
    key(s, "escape")
    wait(read, lambda g: not g["open"], "gallery closed")
    UI["reveal_dock"](s)
    wait(read, lambda g: g["filmstrip"], "filmstrip restored")
    check("filmstrip=true" in s.query_ui_line(), "gallery changed the filmstrip preference")
    return observations


def verify_observations(data):
    views = data["views"]
    check(len(views) == 14 and [g["count"] for g in views] == [COUNT] * 10 + [1, 0, COUNT, COUNT],
          "missing grid, filtered view or empty result")
    check(type(data["inflight"]) is int and 0 <= data["inflight"] <= 3, "thumbnail concurrency exceeded")
    check(math.isfinite(data["first_ms"]) and data["first_ms"] > 0, "invalid time to first grid")
    wheel = data["wheel"]
    for g in [*views, wheel]:
        check(g["open"] is True and g["filmstrip"] is False and g["needed"] == g["inflight"] == 0,
              "not a settled gallery")
        check(0 <= g["first"] <= g["end"] <= g["count"] and g["loaded"] == g["end"] - g["first"],
              "a visible thumbnail was missing")
        if g is not wheel:
            check(g["count"] == 0 or g["first"] <= g["cursor"] < g["end"], "cursor out of view")
        check(g["columns"] > 0 and g["loaded"] <= g["columns"] * (math.ceil(g["bounds"][3] / g["row_height"]) + 1),
              "more than the visible rows were decoded")
    first, selected, right, picked, returned, end, page, back, double, resized = views[:10]
    check(wheel["count"] == COUNT and wheel["cursor"] == right["cursor"] < wheel["first"]
          and wheel["offset"] < right["offset"] and wheel["jobs"] > right["jobs"],
          "wheel failed to move the grid independently of the selection")
    check(wheel["jobs"] == picked["jobs"] and wheel["first"] + wheel["columns"] == picked["cursor"],
          "selecting an already visible card triggered another decode or moved to the wrong card")
    check(picked["cursor"] == returned["cursor"] and abs(wheel["offset"] - returned["offset"]) < 0.5,
          "viewer lost the wheel position")
    check([first["cursor"], selected["cursor"], right["cursor"], end["cursor"], views[-1]["cursor"]]
          == [0, 1, 2, COUNT - 1, 0], "arrow, click, End or Home was lost")
    check(first["jobs"] == right["jobs"] and first["jobs"] < COUNT // 4, "stationary grid decoded unnecessary cards")
    check(page["cursor"] < end["cursor"] and end["first"] > 80, "did not scroll beyond the old cache capacity")
    top = page["offset"] + page["cursor"] // page["columns"] * page["row_height"]
    check(-0.5 <= top <= page["bounds"][3] - page["row_height"] + 0.5, "captured a deferred scroll")
    check(page["cursor"] == back["cursor"] and abs(page["offset"] - back["offset"]) < 0.5,
          "Enter and Escape lost the scroll position")
    check(resized["cursor"] == double["cursor"] and resized["columns"] != double["columns"],
          "window width did not change the column count or dropped the selection")
    check(len(data["frames"]) == 3, "expected three opened cards")
    for shot, expected in zip(data["frames"], (picked, page, double), strict=True):
        check(shot["index"] == expected["cursor"] and matches(shot["pixels"], shot["index"]),
              "opened the wrong photo or sampled stale pixels")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, type=Path)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--allow-desktop-capture", action="store_true")
    args = parser.parse_args()
    if os.name == "nt" and not args.allow_desktop_capture:
        parser.error("Windows requires --allow-desktop-capture on an isolated desktop.")
    binary = args.bin.resolve()
    result = ROOT / "target/v2-contracts/photo-gallery.json"
    with (tempfile.TemporaryDirectory(prefix="iris-grid-") as tmp,
          record_run(ROOT, {"photo-gallery": result}, "release" if args.release else "debug") as run):
        executable = run.watch(binary)
        root = Path(tmp).resolve()
        album = root / "Gallery"
        photos = create_cards(album)
        manifest = root / "cards.json"
        before = inventory(album)
        manifest.write_text(json.dumps(before, sort_keys=True), encoding="utf-8")
        fixtures = {manifest.name: run.watch(manifest)}
        profile = tempfile.TemporaryDirectory(prefix="iris-grid-profile-")
        with profile as folder:
            (Path(folder) / "settings.conf").write_text("locale = en\nphoto_filmstrip = true\n", encoding="utf-8")
            db = Path(folder) / "annotations.json"
            stars = {photos[-1].as_uri(): {"rating": 5}}
            db.write_text(json.dumps(stars), encoding="utf-8")
            with UI["IrisHarnessSession"](binary, timeout=30, profile=profile, native_photos=True) as s:
                data = exercise(s, photos)
            check(json.loads(db.read_text(encoding="utf-8")) == stars, "gallery moved a rating to a hidden photo")
        check(before == inventory(album), "gallery touched its source files")
        verify_observations(data)
        run.passed("photo-gallery", dict(observations=data, executable_sha256=executable, fixtures=fixtures),
                   executable, fixtures)
    print(f"Gallery verified with {COUNT} cards. First visible grid settled within {data['first_ms']:.1f} ms.")


if __name__ == "__main__":
    main()
