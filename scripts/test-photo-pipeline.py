#!/usr/bin/env python3
"""Exercise the native viewer in real, disposable windows with synthetic photographs.

No media library or user profile is read. Windows screen capture requires a
dedicated unobstructed desktop and explicit permission. Only sampled RGB
values and numeric observations enter the receipt.
"""

import argparse
import json
import os
from pathlib import Path
import runpy
import shutil
import sys
import tempfile
import time

import photo_frames as frames
from run_evidence import record_run

ROOT = Path(__file__).resolve().parents[1]
PHOTO = runpy.run_path(str(ROOT / "scripts/test-photo-mode.py"))
UI = PHOTO["UI"]
check, interaction, key, reply, wait = (UI[k] for k in ("check", "interaction", "key", "reply", "wait"))
CARDS = {"a.png": "RGBY", "b.png": "GBYR", "c.png": "BYRG", "replacement.png": "YRGB"}
# Each pair is the visible A and B, in row-major corner order. The two
# alphabets come from independently constructed files, not the player.
VISIBLE = {
    "first": ["RGBY"], "pair": ["RGBY", "GBYR"], "turned": ["RGBY", "BYRG"],
    "burst": ["BYRG"], "replacement": ["YRGB"], "disconnected": ["YRGB"],
}
OCCLUDED_LAYOUT = ["GBYR"]


def at(s, path, *, after=-1, native=None):
    """Require the identity, a committed view and a settled foreground decode."""
    observed = {}

    def current():
        state = interaction(s)
        fields = ("photo_generation", "media_ready", "photo_upgrading", "photo_ready_index",
                  "photo_target_index", "photo_committed_index", "photo_native", "photo_viewport_scene")
        observed.update({field: state.get(field) for field in fields}, path_match=None)
        if (state["photo_generation"] > after and state["media_ready"] and not state["photo_upgrading"]
                and state["photo_ready_index"] is not None
                and state["photo_ready_index"] == state["photo_target_index"] == state["photo_committed_index"]
                and (native is None or state["photo_native"] is native)):
            observed["path_match"] = reply(s, f"photo-path-matches {path}") == "true"
            if observed["path_match"]:
                return state
        return None

    try:
        return wait(current, bool, f"settled frame for {path.name}", timeout=15)
    except AssertionError as exc:
        raise AssertionError(f"{exc} ({observed})") from exc


def rejected(s, path, previous):
    """An unreadable selection keeps the last picture but must not claim that it is ready."""
    s.send(f"open {path}")
    state = wait(lambda: interaction(s),
                 lambda r: r["photo_generation"] > previous["photo_generation"] and r["photo_open_failed"]
                 and not r["media_ready"] and not r["photo_upgrading"], "rejected photo")
    check(state["photo_ready_index"] is None and state["photo_native"] is previous["photo_native"]
          and state["photo_source_size"] == previous["photo_source_size"], "replaced the previous surface")
    check(reply(s, f"photo-path-matches {path}") == "false", "bad input marked ready")
    return state


def opened(s, path, *, native=True):
    previous = interaction(s)["photo_generation"]
    s.send(f"open {path}")
    return at(s, path, native=native, after=previous)


def visible(s, name, output, *, layouts=None):
    expected_layouts = VISIBLE[name] if layouts is None else layouts
    snapshot = s.private_dir / "photo-pipeline.png"

    def read():
        # During an AppKit hide/restore transition the window can briefly
        # become occluded again after its first visible frame. ScreenCaptureKit
        # has no image to sample then, even with a valid viewport.
        if reply(s, "window-visibility") == "occluded":
            return None
        state = reply(s, "state")
        rect, width = frames.video_rect(state), frames.window_width(state)
        if not (rect and len(rect) == 4 and min(rect[2:]) > 0 and width):
            return None
        snapshot.unlink(missing_ok=True)
        check(s.snap(snapshot), "could not capture the test window")
        image = UI["ui"]["load_image_rgb"](snapshot)
        x, y, w, h = rect
        w /= len(expected_layouts)
        return [frames.quadrants(image, (x + i * w, y, w, h), width) for i in range(len(expected_layouts))]

    samples = wait(read, lambda planes: planes and all(frames.layout_matches(p, layout)
                   for p, layout in zip(planes, expected_layouts, strict=True)), f"visible corners in {name}", timeout=8)
    if output:
        shutil.copyfile(snapshot, output / f"{name}.png")
    return [[list(plane[k]) for k in frames.CORNERS] for plane in samples]


def verify_pixels(planes, name, *, layouts=None):
    expected_layouts = VISIBLE[name] if layouts is None else layouts
    if not isinstance(planes, list) or len(planes) != len(expected_layouts):
        raise ValueError("wrong number of comparison planes")
    for plane, layout in zip(planes, expected_layouts, strict=True):
        if (not isinstance(plane, list) or len(plane) != 4
                or any(not isinstance(c, list) or len(c) != 3 or
                       any(type(v) is not int or not 0 <= v <= 255 for v in c) for c in plane)
                or not frames.layout_matches(dict(zip(frames.CORNERS, plane, strict=True)), layout)):
            raise ValueError(f"wrong pixels in {name}")


def verify_observations(data, platform=None):
    if set(data["frames"]) != set(VISIBLE):
        raise ValueError("missing or unexpected rendered frames")
    for name, planes in data["frames"].items():
        verify_pixels(planes, name)
    # Reject unexpected fields and distinguish JSON booleans from integers.
    expected = dict(sequence=[0, 1, 2, 1, 0, 2, 1, 1], burst=[51, 49], windows=2,
                    full=[list(PHOTO["ORIGINAL"])] * 2, peek=["100%", "100%"], restored=[0, 0, 0],
                    held=["100%", "100%"], released=True, private_reuse=False, private_history=False)
    fixed = {k: v for k, v in data.items() if k not in {"resident", "frames", "occlusion"}}
    if json.dumps(fixed, sort_keys=True) != json.dumps(expected, sort_keys=True):
        raise ValueError("incorrect photo switching, private history, or zoom observations")
    mac = sys.platform == "darwin" if platform is None else platform == "macos"
    if mac:
        occlusion = data.get("occlusion")
        if not isinstance(occlusion, list) or len(occlusion) != 3:
            raise ValueError("missing hidden-window checks")
        before, after, planes = occlusion
        if not (type(before) is type(after) is int and 0 < before < after):
            raise ValueError("no repaint after restoring the hidden window")
        verify_pixels(planes, "occlusion", layouts=OCCLUDED_LAYOUT)
    elif "occlusion" in data:
        raise ValueError("unexpected macOS observations")
    # The reference and active plane must both be counted; WIC uses BGRA and
    # ImageIO may pad rows. No exact GPU texture byte assumption is needed.
    if type(data["resident"]) is not int or not 2 * 3600 * 2400 * 3 <= data["resident"] <= 400 * 1024**2:
        raise ValueError("invalid decoded byte count")


def restore_after_turn(s, target):
    """A hidden macOS window can be decoded but still painted with the loading background."""
    status = lambda: reply(s, "window-visibility")
    wait(status, lambda value: value == "visible", "visible before hiding")
    key(s, "cmd-h")
    wait(status, lambda value: value == "occluded", "window hidden")
    hidden_at = time.monotonic()
    before = s.query_ui_json()["renders"]
    opened(s, target, native=True)
    # AppKit signals occlusion at the start of Cmd-H. Immediate reactivation
    # can show one frame and then hide the window again during the animation.
    # Exercise a sustained hidden turn before the single restore request.
    while time.monotonic() - hidden_at < 0.5:
        check(status() == "occluded", "window became visible during the hidden turn")
        time.sleep(0.04)
    check(status() == "occluded", "turn did not finish while hidden")
    reply(s, "focus-window 0")
    wait(status, lambda value: value == "visible", "window restored")
    planes = visible(s, "occlusion", None, layouts=OCCLUDED_LAYOUT)
    return [before, s.query_ui_json()["renders"], planes]


def exercise(binary, album, replacement, output):
    a, b, c = [album / f"{letter}.png" for letter in "abc"]
    rendered, sequence = {}, []
    observed = dict(frames=rendered, sequence=sequence)

    def mark(path, name=None):
        state = at(s, path, native=True)
        sequence.append(state["photo_ready_index"])
        if name:
            rendered[name] = visible(s, name, output)
        return state

    profile = tempfile.TemporaryDirectory(prefix="iris-native-profile-")
    with profile as directory:
        with UI["IrisHarnessSession"](binary, timeout=30, profile=profile) as s:
            reply(s, "focus-window 0")
            s.resize(960, 680)
            opened(s, a)
            first = mark(a, "first")["window_id"]
            key(s, "space")
            at(s, b, native=True)
            key(s, "left")
            at(s, a, native=True)
            if sys.platform == "darwin":
                observed["occlusion"] = restore_after_turn(s, b)
                opened(s, a)
                visible(s, "first", None)
            key(s, "c")
            mark(b, "pair")
            key(s, "z")
            zoomed = at(s, b, native=True)
            check(zoomed["photo_peek"], "peek did not start")
            observed["full"] = [zoomed["photo_reference_size"], zoomed["photo_output_size"]]
            observed["resident"] = zoomed["photo_cache_bytes"]
            check(reply(s, "key-up k") == "ok", "unrelated release was rejected")
            still = interaction(s)
            check(still["photo_peek"], "unrelated key release ended peek")
            observed["peek"] = [zoomed["photo_zoom_label"], still["photo_zoom_label"]]
            check(reply(s, "key-up z") == "ok", "peek release was rejected")
            restored = at(s, b, native=True)
            observed["restored"] = restored["photo_view"]
            observed["released"] = not restored["photo_peek"]
            key(s, "right")
            mark(c, "turned")
            key(s, "escape")
            check(not at(s, c, native=True)["photo_comparing"], "escape did not restore single view")
            key(s, "k")
            key(s, "alt-i")
            held = at(s, c, native=True)
            key(s, "left")
            kept = mark(b)
            observed["held"] = [held["photo_zoom_label"], kept["photo_zoom_label"]]
            key(s, "k")
            key(s, "left")
            start = mark(a)
            check(start["photo_view"] == [0, 0, 0], "zoom survived after unlocking")
            # The net displacement of 100 unpaced keys is +2. A target derived
            # from the last rendered frame instead of the pending intent is wrong.
            turns = ["right"] * 51 + ["left"] * 49
            PHOTO["queue_keys"](s, *turns)
            observed["burst"] = [turns.count(k) for k in ("right", "left")]
            mark(c, "burst")
            before = b.stat()
            shutil.copyfile(replacement, b.with_suffix(".tmp"))
            os.utime(b.with_suffix(".tmp"), ns=(before.st_atime_ns, before.st_mtime_ns))
            b.with_suffix(".tmp").replace(b)
            key(s, "left")
            last = mark(b, "replacement")
            c.unlink()
            failed = rejected(s, c, last)
            check(failed["photo_target_index"] == 2, "removed photo lost its album position")
            rendered["disconnected"] = visible(s, "disconnected", output)
            opened(s, b)
            mark(b)

            reply(s, f"new-window {a}")
            wait(lambda: interaction(s), lambda t: t["window_id"] != first, "independent window")
            opened(s, a)
            observed["windows"] = len(json.loads(reply(s, "windows")))
            key(s, "z")
            if sys.platform == "darwin":
                key(s, "cmd-w")
                wait(lambda: reply(s, "windows"), lambda w: len(json.loads(w)) == 1, "close during peek")
            UI["focus_window"](s, first)
            check(at(s, b, native=True)["photo_view"] == [0, 0, 0], "peer changed the survivor")

            shortcut = f"{UI['MOD']}-shift-n"
            key(s, shortcut)
            wait(lambda: interaction(s), lambda r: r["privacy"], "enter private mode")
            # A fresh name has never been opened publicly. A private -> public
            # transition must not allow the visible frame to refill the cache.
            hidden = album / "private.png"
            shutil.copyfile(a, hidden)
            g = interaction(s)["photo_generation"]
            s.send(f"open {hidden}")
            private = wait(lambda: interaction(s), lambda t: t["photo_generation"] > g and
                           t["media_ready"] and t["photo_native"] and not t["photo_upgrading"], "private photo")
            key(s, shortcut)
            wait(lambda: interaction(s), lambda t: not t["privacy"], "leave private mode")
            check(reply(s, f"photo-path-matches {hidden}") == "true", "private preview did not commit")
            key(s, "c")
            check(not interaction(s)["photo_comparing"], "private frame was pinned")
            public = opened(s, a)
            observed["private_reuse"] = public["photo_cache_hits"] != private["photo_cache_hits"]
            UI["close_all_windows"](s, "photo-pipeline")
        lines = (Path(directory) / "recent.tsv").read_text(encoding="utf-8").splitlines()
        history = [bytes.fromhex(line.split("\t", 1)[0]).decode("utf-8") for line in lines]
        check(any(uri.endswith("/a.png") for uri in history), "could not verify public recent history")
        observed["private_history"] = any(uri.endswith("/private.png") for uri in history)
    return observed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--screenshots", type=Path, help="Create a new directory for local fixture screenshots")
    parser.add_argument("--allow-desktop-capture", action="store_true", help="Required on an isolated Windows desktop")
    args = parser.parse_args()
    try:
        UI["require_frozen_checkout"]("test-photo-pipeline.py")
    except ValueError as error:
        parser.error(str(error))
    if os.name == "nt" and not args.allow_desktop_capture:
        parser.error("Windows captures the desktop rectangle. Supply --allow-desktop-capture on an isolated desktop.")
    if args.screenshots:
        args.screenshots.mkdir(parents=True)
    binary = args.bin.resolve()
    result = ROOT / "target/v2-contracts/photo-pipeline.json"
    with (tempfile.TemporaryDirectory(prefix="iris-pipeline-") as tmp,
          record_run(ROOT, {"photo-pipeline": result}, "release" if args.release else "debug") as run):
        exe = run.watch(binary)
        root = Path(tmp).resolve()
        album = root / "Proof"
        album.mkdir()
        fixtures = {}
        for name, layout in CARDS.items():
            PHOTO["write_card"](root / name, layout)
            fixtures[name] = run.watch(root / name)
            if name != "replacement.png":
                shutil.copyfile(root / name, album / name)
        data = exercise(binary, album, root / "replacement.png", args.screenshots)
        verify_observations(data)
        run.passed("photo-pipeline", dict(executable_sha256=exe, fixtures=fixtures, observations=data), exe, fixtures)
    print("Native photo pipeline: verified 100 queued keys, A/B frame samples, 1:1, privacy, and file identity.")


if __name__ == "__main__":
    main()
