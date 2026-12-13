#!/usr/bin/env python3
"""Drive real GPUI windows and libmpv with temporary settings and synthetic media.

Run with --bin target/debug/iris. Requires ffmpeg and the wasm32-unknown-unknown
Rust target. --sweep N and --covers N run separate workloads for comparing
resource use across builds. They do not impose hardware-dependent memory gates.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import sys
import time

SCRIPTS = Path(__file__).resolve().parent
ui = runpy.run_path(str(SCRIPTS / "plugin-ui-harness.py"))
IrisHarnessSession = ui["IrisHarnessSession"]
MOD = "cmd" if sys.platform == "darwin" else "ctrl"
DURATION = 100
COVERS = 112


def check(ok, message):
    if not ok:
        raise AssertionError(message)


def wait(read, predicate, description, timeout=6.0):
    end = time.monotonic() + timeout
    while True:
        state = read()
        if predicate(state):
            return state
        if time.monotonic() >= end:
            raise AssertionError(f"waiting for {description}, last observation {state}")
        time.sleep(0.02)


def reply(session, command):
    prefix = "[iris/control] " + command.split()[0] + " "
    session.send(command)
    return session.wait_for(prefix)[1][len(prefix):]


def interaction(session):
    return json.loads(reply(session, "interaction"))


def key(session, stroke):
    check(session.send_key(stroke), f"unhandled keystroke {stroke}")


def focus_window(session, window_id):
    windows = json.loads(reply(session, "windows"))
    index = next(w["index"] for w in windows if w["id"] == window_id)
    if index:
        reply(session, f"focus-window {index}")
    return wait(lambda: interaction(session), lambda r: r["window_id"] == window_id,
                f"window {window_id} to receive input")


def check_focus(session):
    start = interaction(session)
    count = start["pause_dispatches"]
    check(start["viewport_focus"], start)
    key(session, f"{MOD}-p")
    for length, stroke in enumerate(("p", "space", "a"), 1):
        key(session, stroke)
        if length == 1:
            # Discovery can invalidate an empty plugin modal while the user types.
            check(reply(session, "refresh-plugin-modal") == "true", "modal refresh was not consumed")
        state = interaction(session)
        check(state["palette_open"] and state["palette_focus"] and not state["viewport_focus"], state)
        check(state["query_chars"] == length and state["pause_dispatches"] == count, state)
    check('palette_q="p a"' in session.query_ui_line(), "palette did not receive the exact text")
    check(session.get_prop("pause") == "yes", "typing changed playback")
    key(session, "escape")
    state = interaction(session)
    check(not state["palette_open"] and not state["palette_focus"] and state["viewport_focus"], state)
    for offset, expected in enumerate(("no", "yes"), 1):
        key(session, "space")
        wait(lambda: session.get_prop("pause"), lambda value: value == expected,
             f"mpv pause={expected}")
        state = interaction(session)
        check(state["pause_dispatches"] == count + offset and state["query_chars"] == 0, state)
    return {"text": "p a", "pause_commands_typing": 0, "pause_commands_after_escape": 2}


def reveal_dock(session):
    size = session.query_ui_json()["window"]
    session.move_mouse(size["w"] * 0.45, size["h"] - 10)


def click(session, bounds):
    check(bounds and min(bounds["w"], bounds["h"]) > 0, f"missing hit target {bounds}")
    x = bounds["x"] + bounds["w"] / 2
    y = bounds["y"] + bounds["h"] / 2
    reply(session, f"click {x:.1f} {y:.1f}")


def check_frameless(session):
    # Use rendered hit targets, including while the header overlays the video.
    def header(mode, visible=True):
        snap = wait(session.query_ui_json, lambda s: (
            s["shell"]["titlebar_mode"] == mode and s["shell"]["titlebar_visible"] == visible
            and bool(s["bounds"]["frame_toggle"]) == visible
        ), f"{mode} titlebar visible={visible}")
        errors = ui["validate_ui_snapshot"](snap, expected_titlebar_mode=mode,
                                             expect_titlebar_hidden=not visible)
        check(not errors, errors)
        return snap

    def video_rect():
        match = re.search(r"video_rect=Some[(](\[[^]]+\])[)]", reply(session, "state"))
        return json.loads(match[1]) if match else None

    def fitted():
        return wait(video_rect, lambda r: (
            r and r[0] == r[1] == 0 and abs(r[2] - r[3] * 16 / 9) <= 1
        ), "16:9 video filling the entire frameless window")

    session.resize(1080, 480)
    if not session.query_ui_json()["directory_open"]:
        key(session, "tab")
    click(session, header("docked")["bounds"]["frame_toggle"])
    wait(session.query_ui_json, lambda s: s["window_frame"] == "frameless", "frameless mode")
    wait(video_rect, lambda r: r and r[0] > 0 and r[1] > 0 and abs(r[2] - r[3] * 16 / 9) <= 1,
         "docked sidebar and header excluded from video fit")
    click(session, header("docked")["bounds"]["sidebar_toggle"])
    session.move_mouse(380, 220)
    first = fitted()
    closed = header("overlay_hover", False)
    check(not closed["shell"]["fit_window_to_video"], "single fit enabled the continuous lock")
    check(first[2:] == [closed["window"][k] for k in ("w", "h")], closed["window"])

    session.move_mouse(380, 8)
    hover = header("overlay_hover")
    check(video_rect() == first, "revealing the header moved the video")
    click(session, hover["bounds"]["presets"])
    session.move_mouse(380, 220)
    wait(lambda: reply(session, "state"), lambda r: "popover=Some(Presets)" in r, "preset menu")
    header("overlay_hover")
    key(session, "escape")
    # Wait until the popover backdrop has left the rendered hit-test tree.
    header("overlay_hover", False)
    session.move_mouse(350, 8)
    click(session, header("overlay_hover")["bounds"]["settings"])
    wait(lambda: reply(session, "state"), lambda r: "settings=true" in r, "settings from overlay")
    session.move_mouse(380, 220)
    key(session, "escape")
    header("overlay_hover", False)
    session.move_mouse(380, 10)
    click(session, header("overlay_hover")["bounds"]["sidebar_toggle"])
    header("docked")
    session.move_mouse(380, 220)
    key(session, "tab")
    header("overlay_hover", False)
    check(fitted() == first, "repeated sidebar toggle changed the fitted window")

    # A manual resize must remain free. A floating drawer must consume no video space.
    small = session.resize(480, 320)
    check(abs(small["window"]["h"] - 320) <= 1, small["window"])
    key(session, "tab")
    wait(lambda: reply(session, "state"), lambda r: "popup=true" in r, "bottom drawer")
    key(session, "tab")
    wait(lambda: reply(session, "state"), lambda r: "popup=false" in r, "dismiss bottom drawer")
    session.move_mouse(200, 8)
    compact = header("overlay_hover")
    check(compact["window"] == small["window"], compact["window"])
    click(session, compact["bounds"]["frame_toggle"])
    wait(session.query_ui_json, lambda s: s["window_frame"] == "standard", "return to standard")
    header("docked")
    session.resize(1200, 660)
    return {"video_rect": first, "drawer_window": small["window"]}


def check_toolbar(session):
    build = runpy.run_path(str(SCRIPTS / "tests" / "toolbar_fixture.py"))["build_toolbar_fixture"]
    plugin = build(session.private_dir / "fixtures")
    session.install_dev_plugin(plugin, expected_plugin_id="test.toolbar")
    results = []

    def visible_dock():
        snap = session.query_ui_json()
        if not snap["bounds"]["dock"]:
            reveal_dock(session)
        return snap

    # Equal physical width, different effective layout width. The final case
    # exercises the same actions in a genuinely narrow window.
    for width, size, shortcut, expected in [
        (1440, "small", "-", 8), (1440, "standard", "0", 4),
        (1440, "large", "=", 4), (1440, "xlarge", "=", 2),
        (960, "standard", "0", 2),
    ]:
        before = session.resize(width, 700)["renders"]
        key(session, f"{MOD}-{shortcut}")
        reveal_dock(session)
        snap = wait(visible_dock, lambda s: (
            s["renders"] > before and s["ui_size"] == size
            and abs(s["window"]["w"] - width) <= 2
            and s["plugins"]["toolbar_buttons"] and s["bounds"]["plugin_overflow"]
        ), f"measured toolbar at width {width} and size {size}")
        errors = ui["validate_ui_snapshot"](snap, expect_dock_visible=True)
        check(not errors, errors)
        buttons = snap["plugins"]["toolbar_buttons"]
        check(len(buttons) == expected and snap["plugins"]["toolbar_total"] == 10, buttons)
        check(buttons[-1]["action_id"] == f"pick-{expected}", buttons)
        click(session, buttons[-1]["bounds"])
        snap = wait(visible_dock, lambda s: picked(s, expected), "inline plugin reply")
        click(session, snap["bounds"]["plugin_overflow"])
        menu = wait(session.query_ui_json, lambda s: s["plugins"]["toolbar_overflow_buttons"],
                    "open +N menu")
        items = menu["plugins"]["toolbar_overflow_buttons"]
        check(items[0]["action_id"] == f"pick-{expected + 1}", items)
        click(session, items[0]["bounds"])
        wait(visible_dock, lambda s: picked(s, expected + 1), "overflow plugin reply")
        results.append({"width": width, "size": size, "inline": expected, "overflow": expected + 1})
    return results


def picked(snap, index):
    buttons = snap["plugins"]["toolbar_buttons"]
    return buttons and buttons[0]["id"] == f"picked-{index}"


def hover(session, second):
    """A cached bucket or the nearby fallback image is insufficient evidence."""
    deadline = time.monotonic() + 5
    target = previous = None
    while True:
        state = interaction(session)
        painted = state["painted_preview"]
        if painted and painted["bucket"] == second:
            return state
        if time.monotonic() >= deadline:
            raise AssertionError(f"preview at {second}s was not painted, last observation {state}")
        bounds = state["timeline"]
        if not bounds:
            reveal_dock(session)
            target = None
        else:
            point = (bounds["x"] + bounds["w"] * (second + 0.5) / DURATION,
                     bounds["y"] + bounds["h"] / 2)
            # Reacquire the timeline after a layout change, loss of hover, or a
            # competing pointer event. Let the in-flight decoder finish otherwise.
            if (target != point or not painted or second in state["hover_buckets"]
                    or painted["id"] != previous):
                session.move_mouse(*point)
                target = point
                previous = painted["id"] if painted else None
        time.sleep(0.02)


def check_privacy(session, movie, close_first):
    key(session, "t")
    first = hover(session, 25)
    session.move_mouse(220, 200)
    other = movie.with_name("second.mp4")
    os.link(movie, other)
    reply(session, f"new-window {other}")
    wait(lambda: interaction(session), lambda r: r["window_id"] != first["window_id"], "second window")
    wait(lambda: session.get_prop("video-params/w"), lambda w: w == "256", "second video")
    check(session.pause_playback(), "could not pause the second video")
    key(session, "down")
    second = hover(session, 65)
    states = {s["window_id"]: s for s in (first, second)}
    volumes = {}
    for wid in states:
        focus_window(session, wid)
        volumes[wid] = session.get_prop("volume")
    check(None not in volumes.values() and len(set(volumes.values())) == 2, volumes)
    profile = session.private_dir / "settings.conf"
    original = profile.with_suffix(".original")
    if profile.exists():
        profile.replace(original)
    # No permission or timing assumptions. The save target is now a directory.
    profile.mkdir()
    for enabled in (True, False):
        session.move_mouse(220, 200)
        key(session, f"{MOD}-shift-n")
        for wid, before in list(states.items()):
            focus_window(session, wid)
            state = wait(lambda: interaction(session),
                         lambda r: r["privacy"] == enabled and not r["painted_preview"],
                         f"privacy={enabled} in window {wid}")
            check(state["preview_epoch"] == before["preview_epoch"] + 1, state)
            check(not state["hover_buckets"] and not state["painted_preview"], state)
            check(state["save_pending"] == enabled and not state["write_blocked"], state)
            check(session.get_prop("volume") == volumes[wid], "peer changed local volume")
            check(session.get_prop("pause") == "yes", "peer changed local pause state")
            states[wid] = hover(session, 35 if enabled else 55)
            session.move_mouse(220, 200)
        if enabled:
            key(session, f"{MOD}-,")
            button = wait(lambda: interaction(session), lambda r: r["retry_settings"],
                          "retry button in Settings")["retry_settings"]
            click(session, button)
            wait(session.query_ui_line, lambda r: "settings.conf" in r, "failed retry warning")
            failed = interaction(session)
            check(failed["privacy"] and failed["save_pending"] and failed["retry_settings"], failed)
            profile.rmdir()
            if original.exists():
                original.replace(profile)
            click(session, failed["retry_settings"])
            wait(lambda: interaction(session),
                 lambda r: not r["save_pending"] and not r["retry_settings"], "successful retry")
            check("privacy_mode = true" in profile.read_text(encoding="utf-8"), "retry lost privacy")
            key(session, "escape")
            for wid, before in states.items():
                state = focus_window(session, wid)
                check(state["privacy"] and not state["save_pending"], state)
                check(state["preview_epoch"] == before["preview_epoch"], "retry reset preview")
    check("privacy_mode = false" in profile.read_text(encoding="utf-8"), "save did not recover")
    result = {"windows": len(states), "transitions": 2, "retry_failed_then_saved": True}
    if sys.platform == "darwin":
        closing, remaining = (first, second) if close_first else (second, first)
        focus_window(session, closing["window_id"])
        key(session, "cmd-w")
        wait(lambda: json.loads(reply(session, "windows")),
             lambda r: len(r) == 1 and r[0]["id"] == remaining["window_id"], "one surviving window")
        reply(session, "focus-window 0")
        reused = hover(session, 55)
        check(reused["painted_preview"] == states[remaining["window_id"]]["painted_preview"],
              "closing a peer invalidated the surviving window's image")
        hover(session, 75)
        result["closed"] = "first" if close_first else "second"
    return result


def memory_sample(pid):
    if sys.platform != "darwin" or not shutil.which("vmmap"):
        return {}
    text = subprocess.check_output(["vmmap", "-summary", str(pid)], text=True, timeout=15)
    sample = {}
    for name, pattern in [
        ("physical_footprint", r"^Physical footprint:\s+(\S+)"),
        ("graphics_resident", r"^IOAccelerator \(graphics\)\s+\S+\s+(\S+)"),
    ]:
        match = re.search(pattern, text, re.MULTILINE)
        if match:
            sample[name] = match.group(1)
    return sample


def sweep(session, passes):
    samples = []
    ids = set()
    for phase, count in (("control", 8), ("eviction", 72)):
        for n in range(2 if phase == "control" else passes):
            for offset in range(72):
                state = hover(session, 16 + offset % count)
                ids.add(state["painted_preview"]["id"])
                check(len(state["hover_buckets"]) <= 64, "hover cache exceeded 64")
            if phase == "eviction":
                check(len(state["hover_buckets"]) == 64, "eviction path not exercised")
            samples.append({
                "phase": phase, "pass": n + 1, "painted_ids_so_far": len(ids),
                "cached": len(state["hover_buckets"]), **memory_sample(session.proc.pid),
            })
    return samples


def sweep_covers(session, passes):
    """Scroll a local directory using the actual keyboard and virtualized list."""
    wait(session.query_ui_line, lambda line: f" rows={COVERS + 1} " in line, "directory scan")
    samples = []
    ids = set()
    if not session.query_ui_json()["directory_open"]:
        key(session, "tab")
    reply(session, "sidebar browse")
    for n in range(passes + 1):
        count = COVERS if n else 8
        key(session, "home")  # parent-directory row
        seen = set()
        for index in range(1, count + 1):
            key(session, "down")
            state = wait(lambda: interaction(session),
                         lambda r: index in dict(r["directory_covers"]), f"cover on row {index}")
            seen.add(dict(state["directory_covers"])[index])
            check(state["video_thumbnails"] <= 96, "directory cache exceeded 96")
        check(len(seen) == count, "two different directory rows reused a cover")
        if n:
            check(state["video_thumbnails"] == 96, "directory cache did not evict")
        ids.update(seen)
        samples.append({
            "phase": "eviction" if n else "control", "pass": n,
            "painted_ids_so_far": len(ids), "cached": state["video_thumbnails"],
            **memory_sample(session.proc.pid),
        })
    return samples


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--sweep", type=int, default=0, help="Only run N oversubscribed timeline passes")
    mode.add_argument("--covers", type=int, default=0, help="Only run N full directory passes")
    mode.add_argument("--close-first", action="store_true", help="On macOS, close the older window first")
    parser.add_argument("--output-report", type=Path)
    args = parser.parse_args()
    if args.sweep < 0 or args.covers < 0:
        parser.error("pass counts must be nonnegative")
    log = args.output_report.with_suffix(".log") if args.output_report else None
    with IrisHarnessSession(args.bin.resolve(), log_path=log) as session:
        folder = session.private_dir / "media"
        folder.mkdir()
        movie = folder / "clip-000.mp4"
        subprocess.run([
            "ffmpeg", "-v", "error", "-nostdin", "-f", "lavfi", "-i",
            f"testsrc2=duration={DURATION}:size=256x144:rate=4", "-an", "-c:v", "libx264",
            "-g", "4", "-crf", "28", "-preset", "veryfast", "-pix_fmt", "yuv420p",
            "-movflags", "+faststart", str(movie),
        ], check=True)
        if args.covers:
            for i in range(1, COVERS):
                os.link(movie, folder / f"clip-{i:03}.mp4")
        session.open_and_wait(movie)
        check(session.pause_playback(), "pause failed")
        wait(lambda: session.get_prop("pause"), lambda value: value == "yes", "initial pause")
        # The macOS display link stops entirely when the window is occluded.
        # Keep only the disposable player visible for frame-dependent checks.
        reply(session, "focus-window 0")
        key(session, "t")
        check(" top=true " in session.query_ui_line(), "test window is not pinned")
        session.resize(1200, 660)
        if args.sweep:
            report = {"timeline": sweep(session, args.sweep)}
        elif args.covers:
            report = {"directory": sweep_covers(session, args.covers)}
        else:
            report = {
                "focus": check_focus(session),
                "frameless": check_frameless(session),
                "toolbar": check_toolbar(session),
                "privacy": check_privacy(session, movie, args.close_first),
            }
    text = json.dumps(report, ensure_ascii=False, indent=2)
    if args.output_report:
        args.output_report.write_text(text + "\n", encoding="utf-8")
    print(text)


if __name__ == "__main__":
    main()
