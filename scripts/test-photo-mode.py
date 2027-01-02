#!/usr/bin/env python3
"""Exercise photo navigation and scaling with the native renderer and mpv fallback."""

import argparse
import json
import math
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile
import time

from photo_frames import CORNERS, SWATCHES, layout_matches, quadrants, video_rect, window_width
from run_evidence import record_run

ROOT = Path(__file__).resolve().parents[1]
UI = runpy.run_path(str(ROOT / "scripts/test-window-interactions.py"))
check, key, wait, interaction, reply = (UI[k] for k in ("check", "key", "wait", "interaction", "reply"))
SCALES = {"menu": 2, "resized": 2, "double_click": 1, "tiny": 1, "panorama": 1}
ORIGINAL = (3600, 2400)
PANORAMA = (400, 40000)
# Three equal-sized cards, in row-major corner order. Metadata alone
# cannot distinguish a new frame from the previous one.
CARDS = {"01.png": "RGBY", "03.png": "GBYR", "04.png": "BYRG"}


def write_card(path, layout):
    w, h = ORIGINAL
    rows = [b"".join(bytes(SWATCHES[key]) * (w // 2) for key in pair)
            for pair in (layout[:2], layout[2:])]
    path.write_bytes(UI["ui"]["encode_rgb_png"](w, h, rows[0] * (h // 2) + rows[1] * (h // 2)))


def rendered_card(s, photo):
    snapshot = s.private_dir / "photo-frame.png"

    def read():
        state = reply(s, "state")
        rect, width = video_rect(state), window_width(state)
        if not (rect and len(rect) == 4 and min(rect[2:]) > 0 and width and width > 0):
            return None
        snapshot.unlink(missing_ok=True)
        check(s.snap(snapshot), "could not capture photo frame")
        return quadrants(UI["ui"]["load_image_rgb"](snapshot), rect, width)

    colors = wait(read, lambda rgb: rgb and layout_matches(rgb, CARDS[photo.name]),
                  f"rendered corners of {photo.name}", timeout=15)
    return [list(colors[angle]) for angle in CORNERS]


def photo_annotation(rating):
    return dict(rating=rating, color="green", rejected=False, markers={
        "seed": dict(id="seed", position_ms="0", label="keep", color="orange"),
    })


def queue_keys(s, *strokes):
    # Waiting between keys would give background work a head start.
    for stroke in strokes:
        s.send(f"key {stroke}")
    for stroke in strokes:
        _, line = s.wait_for(("[iris/control] key ", "[iris/control] bad keystroke "))
        check(line == f"[iris/control] key {stroke} handled=true", f"unexpected key reply {line}")


def info_size(s, private):
    check(interaction(s)["privacy"] is private, "unexpected photo privacy setting")
    key(s, "i")
    box = wait(lambda: s.query_ui_json()["bounds"]["info"], bool, "photo details")
    key(s, "i")
    wait(lambda: reply(s, "state"), lambda t: "info=false" in t, "close photo details")
    return [box["w"], box["h"]]


def check_zoom_limits(s, dock, fit):
    def zoom_at(expected):
        wait(lambda: interaction(s)["photo_view"][0],
             lambda value: abs(value - expected) < 1e-6, f"photo zoom {expected}")

    def click_zoom(stroke):
        box = dock()["photo_zoom"]
        # The square minus/plus buttons flank the measured percentage button.
        x = box["x"] - box["h"] if stroke == "-" else box["x"] + box["w"]
        UI["click"](s, dict(box, x=x, w=box["h"]))

    def change_zoom(action, expected):
        # Record the frame *before* the input. GPUI can paint updated buttons
        # before the control channel even acknowledges the new zoom value.
        before = s.query_ui_json()["renders"]
        action()
        zoom_at(expected)
        wait(s.query_ui_json, lambda ui: ui["renders"] > before, "updated zoom controls")

    fit()
    for forward, reverse, limit in (("=", "-", 6), ("-", "=", -4)):
        step = math.copysign(0.25, limit)
        for n in range(1, int(limit / step)):
            key(s, forward)
            zoom_at(n * step)
        change_zoom(lambda: key(s, forward), limit)
        click_zoom(forward)
        zoom_at(limit)
        key(s, forward)
        zoom_at(limit)
        change_zoom(lambda: click_zoom(reverse), limit - step)
        click_zoom(forward)
        zoom_at(limit)
        key(s, "0")
        fit()


def private_marks(binary, photo):
    # Use a fresh private profile. Toggling privacy in a running app also
    # clears the platform's recent documents, which a test must not touch.
    profile = tempfile.TemporaryDirectory(prefix="iris-private-photo-")
    with profile as directory:
        root = Path(directory)
        (root / "settings.conf").write_text("privacy_mode = true\nlocale = en\n", encoding="utf-8")
        db = root / "annotations.json"
        seed = json.dumps({photo.as_uri(): photo_annotation(4)}).encode()
        db.write_bytes(seed)
        with UI["IrisHarnessSession"](binary, timeout=15, profile=profile) as s:
            UI["open_private_photo"](s, photo)
            reply(s, "focus-window 0")
            s.resize(960, 680)
            size = info_size(s, True)
            key(s, "5")
            wait(s.query_ui_line, lambda t: "Annotations are unavailable for this photo" in t,
                 "reject private photo rating")
            UI["close_last_window"](s, "photo-mode/private")
        check(db.read_bytes() == seed, "private photo annotations were rewritten")
        return size


def panorama_preview(dw, dh):
    # scale=w=-2:h=8192 rounds the short side to an even pixel count. mpv's
    # display height can compensate for that rounding via the pixel aspect ratio.
    width, height = PANORAMA
    edge = 8192
    short = 2 * round(edge * width / height / 2)
    return (type(dw) is int and type(dh) is int and dw == short
            and dh in (edge, round(short * height / width)))


def anchor_error_source_px(sample):
    """Largest X/Y displacement of the source pixel under the cursor, from centered fit to 1:1."""
    viewport, click, pan = (sample[k] for k in ("viewport", "click", "pan"))
    for pair in (viewport, click, pan):
        if (not isinstance(pair, list) or len(pair) != 2
                or not all(type(v) in (int, float) and math.isfinite(v) for v in pair)):
            raise ValueError("invalid double-click coordinates")
    if min(viewport) < 1 or sample["zoom"] <= 0:
        raise ValueError("expected a zoom in from fit")
    # GPUI uses logical window units. Each surface dimension can round
    # by one physical pixel, but both axes must share the same backing scale.
    sw, sh = sample["surface"]
    if abs(sw * viewport[1] - sh * viewport[0]) > sum(viewport):
        raise ValueError("viewport does not match rendered surface")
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
    """Recheck the physical geometry independently of the toolbar label."""
    fields = {"thumbnails", "rating_navigation", "info_size", "private_info_size", "anchor_error_unit",
              "anchor_error_px", "ratings", "manual_to_next_ms", "ready_to_next_ms", "navigation", "frames",
              "preview_width", "preview_height"}
    if set(data) != fields | SCALES.keys():
        raise ValueError("unexpected photo mode observation fields")
    if data["navigation"] != ["03.png", "01.png", "02.mp4", "01.png", "03.png"]:
        raise ValueError("unexpected photo, mixed-media or slideshow sequence")
    # The real dwell starts after dispatch and before readiness is observed.
    # Reject a provably early turn without subtracting polling latency.
    manual, ready = data["manual_to_next_ms"], data["ready_to_next_ms"]
    if not (type(manual) is int and type(ready) is int and manual >= 5000 and 0 < ready <= manual):
        raise ValueError("slideshow did not allow the new photo a full interval")
    if type(data["thumbnails"]) is not int or data["thumbnails"] < 11:
        raise ValueError("not enough thumbnails for the first window")
    if data["rating_navigation"] != ["03.png", "01.png"]:
        raise ValueError("missing immediate page turn after rating")
    for rgb, photo in zip(data["frames"], ("01.png", "03.png", "01.png", "04.png"), strict=True):
        if (not isinstance(rgb, list) or len(rgb) != 4
                or not all(isinstance(pixel, list) and len(pixel) == 3
                           and all(type(c) is int and 0 <= c <= 255 for c in pixel) for pixel in rgb)
                or not layout_matches(dict(zip(CORNERS, rgb)), CARDS[photo])):
            raise ValueError(f"wrong rendered corners for {photo}")
    # Identical file, locale and window. Hidden controls must free space in
    # the inspector, without requiring a specific desktop font or row height.
    normal, private = data["info_size"], data["private_info_size"]
    if not (all(isinstance(pair, list) and len(pair) == 2
                and all(type(v) in (float, int) and math.isfinite(v) and v > 0 for v in pair)
                for pair in (normal, private))
            and normal[0] == private[0] and private[1] < normal[1]):
        raise ValueError("private photo details did not hide personal controls")
    ratings = data["ratings"]
    if (ratings != [photo_annotation(n) for n in (4, 0)]
            or any(type(row["rating"]) is not int or row["rejected"] is not False for row in ratings)):
        raise ValueError("rating or clearing the photo changed its color label or markers")
    if data["menu"]["surface"] == data["resized"]["surface"]:
        raise ValueError("did not observe a resize")
    for name, expected in SCALES.items():
        sample = data[name]
        extra = {"viewport", "click", "pan"} if name == "double_click" else set()
        if set(sample) != {"surface", "zoom", "label"} | extra:
            raise ValueError(f"unexpected geometry fields for {name}")
        width, height = sample["surface"]
        zoom = sample["zoom"]
        if (type(width) is not int or type(height) is not int or min(width, height) <= 0
                or type(zoom) not in (float, int) or not math.isfinite(zoom) or abs(zoom) > 20):
            raise ValueError(f"invalid geometry for {name}")
        w, h = {"tiny": (32, 32), "panorama": PANORAMA}.get(name, ORIGINAL)
        measured = min(width / w, height / h) * 2 ** zoom
        if sample["label"] != f"{expected * 100}%" or not math.isclose(measured, expected, rel_tol=0.002):
            raise ValueError(f"incorrect physical scale for {name}")
    error = anchor_error_source_px(data["double_click"])
    summary = data["anchor_error_px"]
    if not (data["anchor_error_unit"] == "source_px" and type(summary) in (int, float)
            and 0 <= summary <= 1 and error <= 1 and math.isclose(error, summary, abs_tol=1e-9)):
        raise ValueError(f"double-click drift of {error} source pixels disagrees with summary or exceeds 1")
    if not panorama_preview(data["preview_width"], data["preview_height"]):
        raise ValueError("unexpected downscaled panorama display dimensions")


def exercise(s, folder, panorama):
    def opened(path):
        wait(lambda: s.media_is_ready(path), bool, f"expected media {path.name}")
        return path.name

    def sample(name, size, fallback=False):
        # Check the physical canvas independently of the percentage label.
        # Native images are painted on the GPUI surface; fallback panoramas use
        # mpv's output surface dimensions.
        state = reply(s, "state")
        rect, width = video_rect(state), window_width(state)
        check(rect and width, "missing photo viewport")
        if fallback:
            surface = [int(s.get_prop(f"osd-{axis}") or 0) for axis in ("width", "height")]
        else:
            snapshot = s.private_dir / f"surface-{name}.png"
            check(s.snap(snapshot), "could not measure the photo surface")
            scale = UI["ui"]["load_image_rgb"](snapshot).width / width
            surface = [round(v * scale) for v in rect[2:]]

        def read():
            view = interaction(s)
            if fallback:
                check(view["photo_stage"] == "fallback", "expected the oversized photo fallback")
                zoom = float(s.get_prop("video-zoom") or "nan")
            else:
                check(view["photo_native"] and view["photo_source_size"] == list(size),
                      "expected the selected native photo")
                zoom = view["photo_view"][0]
            return {"surface": surface, "zoom": zoom, "label": view["photo_zoom_label"]}

        def at_scale(row):
            w, h = row["surface"]
            scale = min(w / size[0], h / size[1]) * 2 ** row["zoom"]
            return (row["label"] == f"{SCALES[name] * 100}%"
                    and math.isclose(scale, SCALES[name], rel_tol=0.002))

        return wait(read, at_scale, name)

    def dock():
        s.reveal_dock()
        return wait(lambda: interaction(s), lambda d: d["photo_zoom"] and d["filmstrip"], "photo dock")

    def pan():
        return interaction(s)["photo_view"][1:]

    def fit():
        wait(lambda: interaction(s)["photo_view"],
             lambda values: all(abs(v) < 1e-6 for v in values), "centered fit")

    a, b, c, d = [folder / f for f in ("01.png", "02.mp4", "03.png", "04.png")]

    def saved_rating(expected):
        records = UI["read_photo_marks"](s, s.private_dir / "annotations.json")
        check(list(records) == [a.as_uri()], "rating touched the wrong photo")
        record = records[a.as_uri()]
        check(record == photo_annotation(expected) and type(record["rating"]) is int,
              "rating changed the photo's other annotations")
        return record

    s.open_and_wait(a)
    opened(a)
    UI["show_test_window"](s)
    s.resize(960, 680)
    dock()
    thumbs = wait(lambda: interaction(s)["photo_thumbnails"], lambda n: n >= 11, "edge thumbnails")
    frames = [rendered_card(s, a)]
    queue_keys(s, "4", "right")
    rating_navigation = [opened(c)]
    frames.append(rendered_card(s, c))
    rated = saved_rating(4)
    key(s, "left")
    rating_navigation.append(opened(a))
    frames.append(rendered_card(s, a))
    check(interaction(s)["photo_source_size"] == list(ORIGINAL), "original photo not restored")
    details = info_size(s, False)
    check_zoom_limits(s, dock, fit)
    UI["click"](s, dock()["photo_zoom"])
    wait(lambda: reply(s, "state"), lambda t: "popover=Some(PhotoZoom)" in t, "zoom menu")
    for stroke in ("home", "down", "down", "down", "down", "enter"):
        key(s, stroke)
    observed = {"menu": sample("menu", ORIGINAL), "thumbnails": thumbs,
                "rating_navigation": rating_navigation, "info_size": details}
    s.resize(710, 544)
    observed["resized"] = sample("resized", ORIGINAL)
    bounds = dock()["photo_zoom"]
    reply(s, f"right-click {bounds['x'] + bounds['w'] / 2} {bounds['y'] + bounds['h'] / 2}")
    fit()

    # Align to physical pixels even at 125%, 150% and 175% Windows scaling.
    rect = video_rect(reply(s, "state"))
    check(rect, "missing viewport")
    x, y, w, h = rect
    cx, cy = 4 * round((x + w * 5 / 8) / 4), 4 * round((y + h * 3 / 8) / 4)
    reply(s, f"double-click {cx} {cy}")
    full = sample("double_click", ORIGINAL)
    full.update(viewport=[w, h], click=[cx - x, cy - y],
                pan=wait(pan, lambda values: all(0 < abs(v) < 0.5 for v in values), "two-axis photo pan"))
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
    key(s, "x")
    observed["ratings"] = [rated, saved_rating(0)]
    key(s, "right")
    opened(c)
    key(s, "p")
    wait(lambda: interaction(s)["slideshow"], bool, "start slideshow")
    # Deliberately press Left one second into a five-second slide. The old
    # timer must not shorten the manual selection to the remaining four.
    time.sleep(1)
    check(s.media_is_ready(c), "slideshow already left its first photo")
    manual_at = time.monotonic()
    key(s, "left")
    opened(a)
    ready_at = time.monotonic()
    wait(lambda: s.media_is_ready(c), bool, "next slide", timeout=9)
    next_at = time.monotonic()
    observed["manual_to_next_ms"] = round((next_at - manual_at) * 1000)
    observed["ready_to_next_ms"] = round((next_at - ready_at) * 1000)
    sequence.append(opened(c))
    key(s, "p")
    check(not interaction(s)["slideshow"], "slideshow remained active")
    observed["navigation"] = sequence
    queue_keys(s, "right", "right", "left")
    opened(d)
    frames.append(rendered_card(s, d))
    observed["frames"] = frames

    panorama_fallback = False
    for name, path, size in (("tiny", folder / "15.png", (32, 32)),
                             ("panorama", panorama, PANORAMA)):
        s.open_and_wait(path)
        opened(path)
        fallback = False
        if name == "panorama":
            # Windows WIC decodes bounded 400×40000 panoramas natively downscaled to <=8192px,
            # while macOS falls back to mpv. Support both without relaxing dimension checks.
            view = wait(
                lambda: interaction(s),
                lambda v: v["photo_stage"] == "fallback" or (
                    v["photo_native"] and v["photo_source_size"] == list(size) and not v["photo_upgrading"]
                ),
                "panorama decode stage",
            )
            fallback = not view["photo_native"]
            panorama_fallback = fallback
            if fallback:
                wait(lambda: s.get_prop("video-params/h"), lambda v: v == str(size[1]), "panorama dimensions")
        key(s, "alt-i")
        observed[name] = sample(name, size, fallback=fallback)
    if panorama_fallback:
        observed["preview_width"], observed["preview_height"] = wait(
            lambda: tuple(int(s.get_prop(f"video-out-params/{axis}") or 0) for axis in ("dw", "dh")),
            lambda size: panorama_preview(*size), "downscaled panorama display dimensions")
    else:
        observed["preview_width"], observed["preview_height"] = wait(
            lambda: tuple(interaction(s)["photo_output_size"] or (0, 0)),
            lambda size: panorama_preview(*size), "downscaled panorama display dimensions")
    key(s, "g")
    check("filmstrip=true" in s.query_ui_line(), "single photo changed the global strip preference")
    return observed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--release", action="store_true", help="record a release devtools build")
    parser.add_argument("--ffmpeg", default="ffmpeg")
    parser.add_argument("--allow-desktop-capture", action="store_true", help="Required on an isolated Windows desktop")
    args = parser.parse_args()
    try:
        UI["require_frozen_checkout"]("test-photo-mode.py")
    except ValueError as error:
        parser.error(str(error))
    if os.name == "nt" and not args.allow_desktop_capture:
        parser.error("Windows captures a desktop rectangle. Use --allow-desktop-capture on an isolated desktop.")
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
        album.mkdir()
        for name, layout in CARDS.items():
            write_card(album / name, layout)
        subprocess.run([ffmpeg, "-v", "error", "-nostdin", "-f", "lavfi", "-i",
                        "color=c=blue:s=320x180:r=6:d=15", "-an", "-c:v", "mpeg4", album / "02.mp4"],
                       check=True)
        for i in range(5, 15):
            png(album / f"{i:02d}.png", i * 60, (20 - i) * 44)
        png(album / "15.png", 32, 32)
        panorama = png(album.parent / "Solo" / "long.png", *PANORAMA)
        paths = [*album.iterdir(), panorama]
        fixtures.update((p.name, run.watch(p)) for p in paths)
        profile = tempfile.TemporaryDirectory(prefix="iris-photo-profile-")
        with profile as profile_dir:
            (Path(profile_dir) / "settings.conf").write_text("locale = en\n", encoding="utf-8")
            db = Path(profile_dir) / "annotations.json"
            initial = {(album / "01.png").as_uri(): photo_annotation(0)}
            db.write_text(json.dumps(initial), encoding="utf-8")
            with UI["IrisHarnessSession"](binary, timeout=15, profile=profile) as session:
                observed = exercise(session, album, panorama)
                UI["close_last_window"](session, "photo-mode")
            check(json.loads(db.read_text(encoding="utf-8")) == initial, "unexpected annotations after exit")
        observed["private_info_size"] = private_marks(binary, album / "01.png")
        check(set(album.iterdir()) | set(panorama.parent.iterdir()) == set(paths), "media directory changed")
        verify_observations(observed)
        run.passed("photo-mode", {"observations": observed, "fixtures": fixtures,
                                  "executable_sha256": executable}, executable, fixtures)
    print(json.dumps(observed, indent=2))


if __name__ == "__main__":
    main()
