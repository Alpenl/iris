#!/usr/bin/env python3
"""Read long and transparent images, recover from errors, and verify slideshow order in a disposable window."""

import argparse
import json
import math
import os
from pathlib import Path
import runpy
import struct
import sys
import tempfile
import zlib

import photo_frames as frames
from run_evidence import record_run

ROOT = Path(__file__).resolve().parents[1]
PIPE = runpy.run_path(str(ROOT / "scripts/test-photo-pipeline.py"))
UI = PIPE["UI"]
check, click, interaction, key, reply, wait = (UI[k] for k in ("check", "click", "interaction", "key", "reply", "wait"))
CARDS = ("RGBY", "GBYR", "BYRG")
DATES = ("2021:07:15 08:00:01", None, "2018:03:01 11:00:00")
INK = (36, 180, 96)


def dated_png(layout, taken):
    w, h = 640, 480
    top, bottom = [b"".join(bytes(frames.SWATCHES[k]) * (w // 2) for k in pair)
                   for pair in (layout[:2], layout[2:])]
    data = UI["ui"]["encode_rgb_png"](w, h, top * (h // 2) + bottom * (h // 2))
    if taken is None:
        return data
    # TIFF IFD0 -> Exif IFD -> DateTimeOriginal. Independent of the application's parser.
    tiff = (b"II*\0\x08\0\0\0" + struct.pack("<HHHIII", 1, 0x8769, 4, 1, 26, 0)
            + struct.pack("<HHHIII", 1, 0x9003, 2, 20, 44, 0) + taken.encode("ascii") + b"\0")
    return data[:33] + UI["ui"]["_png_chunk"](b"eXIf", tiff) + data[33:]


def fixtures(root):
    paths = {}
    for prefix in ("dates", "broken", "none", "detail"):
        (root / prefix).mkdir()
    for i, (layout, taken) in enumerate(zip(CARDS, DATES, strict=True)):
        paths[f"dates/{i}.png"] = dated_png(layout, taken)
    paths["broken/a.png"] = paths["dates/0.png"]
    paths["broken/b.png"] = b"not a picture\n"
    paths["broken/c.png"] = paths["dates/2.png"]
    paths["none/a.png"] = b"empty image\n"
    paths["none/b.png"] = b"second broken image\n"
    top, bottom = [b"".join(bytes(frames.SWATCHES[k]) * 200 for k in pair) for pair in ("RG", "BY")]
    paths["detail/tall.png"] = UI["ui"]["encode_rgb_png"](400, 40000, top * 20000 + bottom * 20000)
    chunk = UI["ui"]["_png_chunk"]
    row = b"\0" + b"\xff\0\xff\0" * 384 + bytes((*INK, 128)) * 384 + bytes((*INK, 255)) * 384
    paths["detail/alpha.png"] = (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 1152, 768, 8, 6, 0, 0, 0))
                                 + chunk(b"IDAT", zlib.compress(row * 768)) + chunk(b"IEND", b""))
    for name, contents in paths.items():
        (root / name).write_bytes(contents)
    return tuple(paths)


def viewport(s):
    state = reply(s, "state")
    rect = frames.video_rect(state)
    width = frames.window_width(state)
    check(rect and min(rect[2:]) > 0 and width, "missing viewport")
    return rect, width


def capture(s):
    rect, width = viewport(s)
    path = s.private_dir / "reading.png"
    path.unlink(missing_ok=True)
    check(s.snap(path), "cannot capture reading window")
    return frames.capture_srgb(path, UI["ui"]), rect, width


def corners(s):
    samples = frames.quadrants(*capture(s))
    return [list(samples[k]) for k in frames.CORNERS]


def match(c, target, tolerance=12):
    return (isinstance(c, list) and len(c) == 3 and all(type(v) is int and 0 <= v <= 255 for v in c)
            and all(abs(a - b) <= tolerance for a, b in zip(c, target, strict=True)))


def correct_card(values, layout):
    return len(values) == 4 and all(match(v, frames.SWATCHES[k])
                                    for v, k in zip(values, layout, strict=True))


def card(s, layout):
    return wait(lambda: corners(s), lambda v: correct_card(v, layout), f"visible card {layout}", timeout=9)


def failed(s, index, previous):
    # While preparing B, its pending index and generation can coexist with
    # the failed-photo flag retained from A. Wait for B to finish as well.
    return wait(lambda: interaction(s), lambda r: r["photo_generation"] > previous
                and r["photo_stage"] == "failed"
                and r["photo_target_index"] == index and r["photo_open_failed"]
                and not r["media_ready"] and r["photo_ready_index"] is None,
                f"unreadable selection #{index}", timeout=12)


def long_image(s, path):
    initial = PIPE["opened"](s, path, native=None)
    check(not initial["photo_fit_width"], "long images must not implicitly change the fit mode")
    UI["reveal_dock"](s)
    click(s, wait(lambda: interaction(s), lambda r: r["photo_zoom"], "zoom button")["photo_zoom"])
    row = wait(lambda: interaction(s), lambda r: r["photo_width_index"] is not None, "width option")
    for stroke in ["home"] + ["down"] * row["photo_width_index"] + ["enter"]:
        key(s, stroke)

    def offset():
        return interaction(s)["photo_scroll_y"]

    top = wait(offset, lambda pair: pair and pair[1] > 1000 and pair[0] == 0, "top of the long image")
    top_rgb = card(s, "RGRG")
    (x, y, w, h), _ = viewport(s)
    center = f"{x+w/2:.1f} {y+h/2:.1f}"
    check(reply(s, f"wheel {center} -1") == "ok", "wheel not delivered")
    middle = wait(offset, lambda pair: pair and 0 < pair[0] < pair[1], "first scroll")
    s.resize(806, 602)
    resized = wait(offset, lambda pair: pair and pair[1] < middle[1] * .95 and pair[0] > 0, "resized page")
    (x, y, w, h), _ = viewport(s)
    for _ in range(40):
        before = offset()
        if before[0] == before[1]:
            break
        check(reply(s, f"wheel {x+w/2:.1f} {y+h/2:.1f} -200") == "ok", "wheel not delivered")
        wait(offset, lambda pair: pair and pair[0] > before[0], "downward scroll")
    bottom = offset()
    bottom_rgb = card(s, "BYBY")
    key(s, "0")
    wait(lambda: interaction(s), lambda r: not r["photo_fit_width"], "restore fit")
    s.resize(1010, 700)
    return dict(top=top, step=middle, resized=resized, bottom=bottom, first=top_rgb, last=bottom_rgb)


def alpha_samples(s):
    im, (x, y, w, h), width = capture(s)
    scale, length = im.width / width, min(w, h)
    def point(u):
        return list(frames.pixel(im, (x + w/2 + u*length)*scale, (y + h/2 - 38)*scale))
    return dict(background=[point(-.50 + i*.009) for i in range(18)], half=point(0), solid=point(.42))


def alpha_visible(sample, mode):
    values = sample["background"]
    if not match(sample["solid"], INK) or len(values) != 18:
        return False
    if mode == "checker":
        return (all(max(v) - min(v) < 4 and 110 <= v[0] <= 210 for v in values)
                and min(v[0] for v in values) <= 137 and max(v[0] for v in values) >= 182)
    color = 0 if mode == "dark" else 255
    return all(match(v, [color]*3) for v in values)


def backgrounds(s, path, native):
    PIPE["opened"](s, path, native=native)
    samples = {}
    for mode in ("dark", "light", "checker"):
        check(reply(s, "photo-background " + mode) == "ok", f"unavailable {mode}")
        wait(lambda: interaction(s), lambda r: r["photo_background"] == mode, "background choice")
        samples[mode] = wait(lambda: alpha_samples(s), lambda v: alpha_visible(v, mode),
                             f"{mode} pixels", timeout=10)
        print(f"{'native' if native else 'mpv'} {mode} at 50% alpha: {samples[mode]['half']}", flush=True)
    check(reply(s, "photo-background dark") == "ok", "restore dark")
    return samples


def unreadable(s, root):
    # A cold folder can still be navigated without a single decodable file.
    s.send(f"open {root / 'none'}")
    first = failed(s, 0, 0)
    key(s, "p")
    wait(lambda: interaction(s), lambda r: r["slideshow"], "start on bad image")
    second = failed(s, 1, first["photo_generation"])
    stopped = wait(lambda: interaction(s), lambda r: not r["slideshow"], "stop after all failed", timeout=14)
    a, _, c = [root / f"broken/{k}.png" for k in "abc"]
    previous = PIPE["opened"](s, a, native=None)
    rows = []
    for stroke, path, source, target in (("right", c, 0, 2), ("left", a, 2, 0)):
        key(s, stroke)
        rejected = failed(s, 1, previous["photo_generation"])
        # Even a handled shortcut must never apply to the retained picture.
        s.send_key("5")
        retained = card(s, CARDS[source])
        key(s, stroke)
        previous = PIPE["at"](s, path, after=rejected["photo_generation"], native=None)
        rows.append(dict(index=rejected["photo_target_index"], retained=retained,
                         to=previous["photo_ready_index"], recovered=card(s, CARDS[target])))
    return dict(cold=[first["photo_target_index"], second["photo_target_index"]],
                stopped=stopped["photo_generation"] == second["photo_generation"], turns=rows)


def shuffle(s, paths):
    r = PIPE["opened"](s, paths[0], native=None)
    order = [dict(index=r["photo_ready_index"], rgb=card(s, CARDS[0]))]
    key(s, "shift-p")
    key(s, "p")
    wait(lambda: interaction(s), lambda t: t["slideshow"] and t["photo_shuffled"], "shuffled slideshow")
    for _ in range(len(paths)):
        r = wait(lambda: interaction(s), lambda t: t["photo_generation"] > r["photo_generation"]
                 and t["media_ready"] and t["photo_ready_index"] is not None, "automatic photo turn", timeout=14)
        i = r["photo_ready_index"]
        check(r["slideshow"] and r["photo_shuffled"] and reply(s, f"photo-path-matches {paths[i]}") == "true",
              "stale or manual slideshow frame")
        order.append(dict(index=i, rgb=card(s, CARDS[i])))
    key(s, "p")
    key(s, "shift-p")
    wait(lambda: interaction(s), lambda t: not t["slideshow"] and not t["photo_shuffled"], "stop shuffle")
    return order


def sort_by_date(s, paths):
    def sort_mode(wanted):
        if not s.query_ui_json()["directory_open"]:
            key(s, "tab")
        reply(s, "sidebar browse")
        for _ in range(9):
            row = wait(lambda: interaction(s), lambda r: r["photo_sort_button"] and not r["photo_sorting"],
                       "finished directory sort", timeout=12)
            if row["photo_sort"] == wanted:
                key(s, "tab")
                wait(s.query_ui_json, lambda t: not t["directory_open"], "dismiss sidebar")
                return
            click(s, row["photo_sort_button"])
            wait(lambda: interaction(s), lambda r: r["photo_sort"] != row["photo_sort"], "cycle sort")
        raise AssertionError(f"missing sort mode {wanted}")

    data = {}
    PIPE["opened"](s, paths[0], native=None)
    for order, expected in (("Desc", (0, 2, 1)), ("Asc", (2, 0, 1))):
        sort_mode("DateTaken-" + order)
        items = []
        for rank, index in enumerate(expected):
            if rank == 0:
                row = PIPE["opened"](s, paths[index], native=None)
            else:
                key(s, "right")
                row = PIPE["at"](s, paths[index], native=None)
            items.append(dict(rank=row["photo_ready_index"], rgb=card(s, CARDS[index])))
        data[order] = items
    sort_mode("Name-Asc")
    return data


def verify_observations(data, platform=None):
    def require(ok):
        if not ok:
            raise ValueError("incomplete or inconsistent photo reading observations")

    require(set(data) == {"default_native", "errors", "shuffle", "dates", "long", "alpha"})
    system = platform or ("macos" if sys.platform == "darwin" else "windows")
    require(system in {"macos", "windows"} and data["default_native"] is False)
    errors = data["errors"]
    require(errors["cold"] == [0, 1] and errors["stopped"] is True and len(errors["turns"]) == 2)
    for row, (a, b) in zip(errors["turns"], ((0, 2), (2, 0)), strict=True):
        require(row["index"] == 1 and row["to"] == b and correct_card(row["retained"], CARDS[a])
                and correct_card(row["recovered"], CARDS[b]))
    indices = [row["index"] for row in data["shuffle"]]
    require(len(indices) == 4 and indices[0] == 0 and sorted(indices[:3]) == [0, 1, 2] and indices[2] != indices[3])
    for row in data["shuffle"]:
        i = row["index"]
        require(type(i) is int and 0 <= i < 3 and correct_card(row["rgb"], CARDS[i]))
    for order, expected in (("Desc", (0, 2, 1)), ("Asc", (2, 0, 1))):
        observed = data["dates"][order]
        require(len(observed) == len(expected))
        for rank, (row, index) in enumerate(zip(observed, expected, strict=True)):
            require(row["rank"] == rank and correct_card(row["rgb"], CARDS[index]))
    tall = data["long"]
    top, step, resized, end = (tall[k] for k in ("top", "step", "resized", "bottom"))
    require(all(len(v) == 2 and all(type(n) in (int, float) and math.isfinite(n) for n in v)
                for v in (top, step, resized, end)))
    require(top[0] == 0 < step[0] < top[1] == step[1] and 0 < resized[0] < resized[1] < top[1]
            and end[0] == end[1] == resized[1] and abs(step[0]/step[1] - resized[0]/resized[1]) < .0001
            and correct_card(tall["first"], "RGRG") and correct_card(tall["last"], "BYBY"))
    require(set(data["alpha"]) == {"native", "mpv"})
    for modes in data["alpha"].values():
        for mode in ("dark", "light", "checker"):
            require(alpha_visible(modes[mode], mode))
        a, b, c = (modes[k]["half"] for k in ("dark", "light", "checker"))
        # Convert INK to the compositor's colour space, blend at 128/255
        # over black, white, #808080 or #C0C0C0, then sample in sRGB.
        # The same source maps to (87,177,104) in the Display P3 profile.
        palettes = [((18, 90, 48), (145, 217, 175), (82, 154, 112), (114, 186, 144))]
        if system == "macos":
            palettes.append(((23, 90, 48), (158, 218, 176), (93, 155, 113), (126, 186, 145)))
        require(any(match(a, dark, 6) and match(b, light, 6)
                    and any(match(c, gray, 6) for gray in tiles)
                    for dark, light, *tiles in palettes))


def exercise(binary, root):
    profile = tempfile.TemporaryDirectory(prefix="iris-reading-profile-")
    alpha = root / "detail/alpha.png"
    paths = [root / f"dates/{i}.png" for i in range(3)]
    with profile as directory:
        with UI["IrisHarnessSession"](binary, timeout=30, profile=profile, native_photos=None) as s:
            reply(s, "focus-window 0")
            s.resize(1010, 700)
            results = dict(errors=unreadable(s, root), default_native=interaction(s)["photo_native"])
            results["shuffle"] = shuffle(s, paths)
            results["dates"] = sort_by_date(s, paths)
            results["long"] = long_image(s, root / "detail/tall.png")
            native = results["default_native"]
            results["alpha"] = {"native" if native else "mpv": backgrounds(s, alpha, native)}
        db = Path(directory) / "annotations.json"
        check(not db.exists() or json.loads(db.read_text(encoding="utf-8")) == {},
              "rating an unreadable file marked the retained picture")
    with UI["IrisHarnessSession"](binary, timeout=30, native_photos=not native) as s:
        reply(s, "focus-window 0")
        s.resize(1010, 700)
        results["alpha"]["mpv" if native else "native"] = backgrounds(s, alpha, not native)
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, type=Path)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--allow-desktop-capture", action="store_true")
    args = parser.parse_args()
    if os.name == "nt" and not args.allow_desktop_capture:
        parser.error("Windows requires --allow-desktop-capture on an isolated desktop.")
    binary = args.bin.resolve()
    result = ROOT / "target/v2-contracts/photo-reading.json"
    with (tempfile.TemporaryDirectory(prefix="iris-reading-") as tmp,
          record_run(ROOT, {"photo-reading": result}, "release" if args.release else "debug") as run):
        executable = run.watch(binary)
        root = Path(tmp).resolve()
        inventory = fixtures(root)
        watched = {name.replace("/", ":"): run.watch(root / name) for name in inventory}
        data = exercise(binary, root)
        verify_observations(data)
        run.passed("photo-reading", dict(observations=data, executable_sha256=executable, fixtures=watched),
                   executable, watched)
    print("Verified width-fit, alpha on both backends, date order, shuffled slides and unreadable photos.")


if __name__ == "__main__":
    main()
