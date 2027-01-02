#!/usr/bin/env python3
"""Exercise native and Wasm panels with a real GPUI player and detached tool windows."""
from pathlib import Path
import argparse
import json
import runpy
import subprocess
import sys
import tempfile
import time

driver = runpy.run_path(str(Path(__file__).with_name("test-window-interactions.py")))
Session = driver["IrisHarnessSession"]
check, reply, wait, mod = driver["check"], driver["reply"], driver["wait"], driver["MOD"]


def constrained_panels(binary, movie):
    """Keep cancelled preferences, but commit the visible size of a real move."""
    for side, priority, dx, before, during, committed in [
        ("files", "playlist", -1, (258, 300, 342), (257, 301, 342), (257, 601, 342)),
        ("playlist", "browse", 1, (342, 300, 258), (342, 301, 257), (342, 601, 257)),
    ]:
        profile = tempfile.TemporaryDirectory(prefix="iris-splitter-")
        with profile as root:
            layout = Path(root) / "panel-layout"
            layout.mkdir()
            saved = {"files": b"left\t342\t248\n", "playlist": b"right\t342\t248\n"}
            for name, data in saved.items():
                (layout / f"{name}.tsv").write_bytes(data)
            (Path(root) / "settings.conf").write_text("auto_update=off\n", encoding="utf-8")

            def disk():
                return {name: (layout / f"{name}.tsv").read_bytes() for name in saved}

            with Session(binary, profile=profile) as s:
                driver["focus_test_window"](s)
                s.open_and_wait(movie)
                paused = s.pause_playback()
                check(paused, "pause_playback failed")
                owner = driver["interaction"](s)["window_id"]

                def resize(width):
                    s.resize(width, 640)
                    bounds = driver["interaction"](s)["window_bounds"]
                    check(bounds and bounds["w"] > 0 and bounds["h"] > 0, f"invalid window bounds: {bounds}")
                    return bounds

                def widths(expected):
                    # Measure painted widths independently of preference and tab order.
                    def measured():
                        rect = driver["video_rect"](s)
                        if rect:
                            window = s.query_ui_json()["window"]
                            return (rect[0], rect[2], window["w"] - rect[0] - rect[2])
                    observed = wait(measured, lambda got: got and all(
                        abs(actual - want) < 0.6 for actual, want in zip(got, expected)
                    ), f"painted left / center / right {expected}")
                    state = driver["interaction"](s)
                    check(state["window_id"] == owner and state["viewport_focus"],
                          f"lost owner window or viewport focus: {state}")
                    check(state["window_bounds"] == outer, f"window bounds changed: {(outer, state['window_bounds'])}")
                    return observed

                outer = resize(900)
                reply(s, f"sidebar {priority}")
                initial = widths(before)
                start_bounds = outer
                panels = json.loads(reply(s, "panel-state"))["native"]
                x, y, w, h = next(p["header"] for p in panels if p["panel"] == side)
                grip = x + w - 2 if dx < 0 else x + 2

                def drag(step, delta=0):
                    res = reply(s, f"drag-{step} {grip+delta} {y+h+20}")
                    check(res == "ok", f"drag-{step} failed: {res}")

                drag("start")
                drag("move", dx)
                preview = widths(during)
                check(disk() == saved, f"preview unexpectedly wrote disk: {disk()}")
                other = driver["new_player"](s)
                driver["close_player"](s, other)
                driver["focus_window"](s, owner)
                cancelled = widths(before)
                drag("start")
                drag("move", dx)
                widths(during)
                driver["key"](s, "escape")
                widths(before)
                drag("end", dx)
                outer = resize(1200)
                widths((342, 516, 342))
                check(disk() == saved, f"escape-cancelled drag wrote disk: {disk()}")
                outer = resize(900)
                widths(before)
                # Release at the origin, both with and without a preview.
                for travel in (0, dx):
                    drag("start")
                    if travel:
                        drag("move", travel)
                        widths(during)
                    drag("end")
                    widths(before)
                    check(disk() == saved, f"zero-delta drag wrote disk: {disk()}")
                drag("start")
                drag("move", dx)
                widths(during)
                outer = resize(1200)
                drag("end", dx)
                wide = widths((342, 516, 342))
                check(disk() == saved, f"resize-cancelled drag wrote disk: {disk()}")
                outer = resize(900)
                widths(before)
                # Returning to the original window size cannot revive a stale drag.
                drag("start")
                drag("move", dx)
                widths(during)
                outer = resize(1200)
                widths((342, 516, 342))
                outer = resize(900)
                widths(before)
                drag("end", dx)
                widths(before)
                check(disk() == saved, f"stale drag wrote disk: {disk()}")
                drag("start")
                drag("move", dx)
                widths(during)
                drag("end", dx)
                widths(during)
                outer = resize(1200)
                actual = widths(committed)
                check(s.get_prop("pause") == "yes" and s.media_is_ready(movie),
                      "splitter drag disturbed playback")
                expected = {**saved, side: saved[side].replace(b"342", b"257")}
                check(disk() == expected, f"unexpected committed layout on disk: {disk()}")
                if side == "files":
                    # Fullscreen hides the panels without reassigning the
                    # space reserved for each edge in the normal window.
                    normal = s.query_ui_json()["window"]
                    driver["key"](s, "f")
                    wait(lambda: reply(s, "state"), lambda r: " fullscreen=true " in r, "fullscreen")
                    if sys.platform == "darwin":
                        # AppKit sets the flag before its Space transition finishes.
                        time.sleep(1.25)

                    def filled():
                        full = s.query_ui_json()["window"]
                        rect = driver["video_rect"](s)
                        if rect and all(abs(a - b) < 1 for a, b in zip(rect, (0, 0, full["w"], full["h"]))):
                            return full

                    full = wait(filled, bool, "fullscreen without docked panels")
                    check(not json.loads(reply(s, "panel-state"))["native"],
                          "native panels remained visible in fullscreen")
                    check(disk() == expected, f"fullscreen altered saved layout: {disk()}")
                    driver["key"](s, "f")
                    wait(lambda: reply(s, "state"), lambda r: " fullscreen=false " in r, "exit fullscreen")
                    wait(s.query_ui_json, lambda u: u["window"] == normal, "restored window size")
                    widths(committed)
                    check(s.get_prop("pause") == "yes" and s.media_is_ready(movie),
                          "fullscreen transition disturbed playback")
                    check(disk() == expected, f"exiting fullscreen altered saved layout: {disk()}")
                    print(f"PASS: fullscreen {full} returned to {normal} and {actual}")
                driver["close_last_window"](s, "splitter release")
            check(disk() == expected, f"layout changed on shutdown: {disk()}")
            print(f"PASS: {side} start={initial} drag={preview} cancel={cancelled} wide={wide} committed={actual}"
                  f" outer={start_bounds} expanded={outer}")


def native_panels(s, movie):
    """Drive the actual frame, including tab selection and native child windows."""
    def panels():
        return {p["panel"]: p for p in json.loads(reply(s, "panel-state"))["native"]}

    def frame(name, mode="dock", edge=None):
        p = wait(panels, lambda ps: name in ps and ps[name]["active"]
                 and ps[name]["mode"] == mode and (edge is None or ps[name]["edge"] == edge)
                 and ps[name]["header"][2] > 0, name + " " + mode)[name]
        return p["header"]

    def grip(name, mode="dock"):
        # A panel sharing its frame is dragged by its own tab, otherwise by the header.
        header, tab = frame(name, mode), panels()[name]["tab"]
        return tab if tab[2] > 0 else header

    def drag(name, target, mode="dock"):
        x, y, _, h = grip(name, mode)
        tx, ty = target
        for step, a, b in (("start", x + 25, y + h / 2), ("move", tx, ty), ("end", tx, ty)):
            res = reply(s, f"drag-{step} {a} {b}")
            check(res == "ok", f"drag-{step} failed: {res}")
            time.sleep(0.16)

    def open_tab(name):
        target = "browse" if name == "files" else "playlist"
        res = reply(s, f"sidebar {target}")
        check(res == target, f"sidebar {target} failed: {res}")
        time.sleep(0.25)
        frame(name)

    def click(x, y):
        res = reply(s, f"click {x} {y}")
        check(bool(res) and "failed" not in res and "error" not in res, f"click failed: {res}")
        time.sleep(0.20)

    def detach(name):
        # Front the player after using a child. On macOS an occluded parent
        # can publish state before GPUI has replaced the old hit-test tree.
        driver["focus_test_window"](s)
        x, y, w, h = frame(name)
        click(x + w - 88, y + h / 2)
        dx, dy, dw, dh = wait(panels, lambda ps: ps[name]["detach"][2] > 0,
                              name + " painted detach button")[name]["detach"]
        click(dx + dw / 2, dy + dh / 2)
        wait(panels, lambda ps: ps[name]["mode"] == "window" and ps[name]["header"][1] < 8,
             name + " child window")
        res = reply(s, f"panel-window {name} key down")
        check(res.endswith("true"), f"panel-window {name} key down failed: {res}")
        time.sleep(0.15)

    def reattach(name):
        x, y, w, h = frame(name, "window")
        res = reply(s, f"panel-window {name} click {x + w - 60} {y + h / 2}")
        check(res.endswith("true"), f"panel-window {name} reattach click failed: {res}")
        time.sleep(0.3)
        frame(name)

    reply(s, "focus-window 0")
    s.open_and_wait(movie)
    s.send("mpv set pause yes")
    s.resize(1200, 760)
    time.sleep(0.4)
    open_tab("files")
    start = panels()
    check(not start["playlist"]["active"], f"playlist unexpectedly active: {start}")
    for name in ("files", "playlist"):
        open_tab(name)
        for edge, pt in (("top", (570, 10)), ("left", (10, 345)),
                         ("bottom", (570, 754)), ("right", (1192, 340))):
            drag(name, pt)
            frame(name, edge=edge)
        drag(name, (500, 280))
        frame(name, "float")
        s.resize(480, 320)
        time.sleep(0.35)
        x, y, w, h = frame(name, edge="bottom")
        check(0 <= x < x + w <= 481 and w > 470 and 96 <= y < y + h <= 321,
              f"narrow layout bounds out of range: {panels()}")
        check(sum(p["active"] for p in panels().values()) == 1,
              f"expected one active narrow panel: {panels()}")
        # Select the other tab and return, without changing wide placements.
        other = "playlist" if name == "files" else "files"
        tabs = {k: p["tab"] for k, p in panels().items()}
        check(tabs["files"][0] < tabs["playlist"][0], f"unexpected tab order: {tabs}")
        for selected in (other, name):
            tx, ty, tw, th = tabs[selected]
            click(tx + tw / 2, ty + th / 2)
            frame(selected, edge="bottom")
            check({k: p["tab"] for k, p in panels().items()} == tabs,
                  f"tab geometry changed: {panels()}")
        s.resize(1200, 760)
        time.sleep(0.25)
        drag(name, (10, 320) if name == "files" else (1192, 320), "float")
        frame(name, edge="left" if name == "files" else "right")
    ps = panels()
    check(set(ps) == {"files", "playlist"} and all(p["active"] for p in ps.values()),
          f"expected both native panels active: {ps}")
    # Local auto-continue rows start collapsed. Expose both fixture videos
    # before using End in the detached window with an empty manual queue.
    x, y, w, h = frame("playlist")
    click(x + w / 2, y + h + 196)
    wait(lambda: driver["interaction"](s), lambda u: u["playlist_upcoming_expanded"],
         "visible playlist source rows")
    detach("files")
    # The group toggle controls the player only, even when a sibling is detached.
    driver["key"](s, "tab")
    wait(panels, lambda ps: list(ps) == ["files"] and ps["files"]["mode"] == "window",
         "detached Files survives hiding the player group")
    res = reply(s, "panel-window files key down")
    check(res.endswith("true"), f"detached files key down failed: {res}")
    driver["focus_test_window"](s)
    before = s.query_ui_json()["renders"]
    driver["key"](s, "tab")
    wait(s.query_ui_json, lambda u: u["directory_open"] and u["renders"] > before,
         "player group painted again")
    detach("playlist")
    ps = panels()
    check(set(ps) == {"files", "playlist"} and all(p["mode"] == "window" for p in ps.values()),
          f"expected both native panels detached: {ps}")
    # A navigation key alone must not change playback. Enter in the child
    # should load the selected sibling in the existing player.
    check(s.get_prop("pause") == "yes", "detaching panels unpaused playback")
    # The file list can start with a parent-directory row. Select both
    # test videos relative to the end of the list.
    for name, keys, expected in (
        ("playlist", ("end", "enter"), movie.with_name("z-study.mp4")),
        ("files", ("end", "up", "enter"), movie),
    ):
        for k in keys:
            res = reply(s, f"panel-window {name} key {k}")
            check(res.endswith("true"), f"panel-window {name} key {k} failed: {res}")
        wait(lambda: s.media_is_ready(expected), bool, f"detached {name} switched the player")
        s.send("mpv set pause yes")
        wait(lambda: s.get_prop("pause"), lambda value: value == "yes", "pause selected video")
    reattach("playlist")
    reattach("files")
    check(frame("files")[0] < 10 and frame("playlist")[0] > 600,
          "reattached native panels returned to unexpected sides")
    check(s.get_prop("pause") == "yes", "list navigation changed playback")
    x, y, w, h = frame("files")
    click(x + w - 17, y + h / 2)
    wait(panels, lambda ps: list(ps) == ["playlist"], "independent close")
    open_tab("files")
    ps = panels()
    check(ps["files"]["edge"] == "left" and ps["playlist"]["edge"] == "right",
          f"reopened panel edges changed: {ps}")
    print("PASS: native files and playlist, four edges each, floating, narrow layout, "
          "two detached windows, keyboard and media switch, reattachment, group hide/show and independent close/reopen")


def exercise(s, examples, movie):
    def state():
        return json.loads(reply(s, "panel-state"))

    def note():
        return next((d for d in state()["docs"] if d["mount"] == mount), None)

    def click(x, y):
        res = reply(s, f"click {x} {y}")
        check(bool(res) and "failed" not in res and "error" not in res, f"click failed: {res}")
        time.sleep(0.16)

    def drag(x, y, tx, ty):
        for step, a, b in (("start", x, y), ("move", (x + tx) / 2, (y + ty) / 2),
                           ("move", tx, ty), ("end", tx, ty)):
            res = reply(s, f"drag-{step} {a} {b}")
            check(res == "ok", f"drag-{step} failed: {res}")
            time.sleep(0.10)

    def key(k):
        driver["key"](s, k)
        time.sleep(0.06)

    def open_notes():
        # Both native notes and the example panel match "notes". Include
        # the plugin namespace while exercising the real palette shortcut.
        for k in [f"{mod}-p", *"example", "space", *"notes", "enter"]:
            key(k)
        fresh = wait(state, lambda a: any(p["panel"] == "notes" for p in a["panels"]), "open notes")
        return next(p["id"] for p in fresh["panels"] if p["panel"] == "notes")

    reply(s, "focus-window 0")
    for guest in ("example.notes", "example.text-preview"):
        s.install_dev_plugin((examples / (guest + ".irisplugin")).resolve(), expected_plugin_id=guest)
    s.open_and_wait(movie)
    s.send("mpv set pause yes")
    time.sleep(0.5)
    width, height = 1160, 740
    s.resize(width, height)
    mount = open_notes()
    doc = wait(note, lambda d: d and d["revision"] == 1 and d["bounds"][2] > 0, "initial document")
    session = doc["session"]
    x, y, w, h = doc["bounds"]
    click(x + 10, y + 8)
    wait(note, lambda d: d["focused"], "editor focus")
    for k in ["a", "space", "b", "enter", "c", f"{mod}-z", f"{mod}-shift-z", f"{mod}-enter"]:
        key(k)
    wait(note, lambda d: d["bytes"] == 5 and d["accepted"] == d["revision"], "stored submission")
    check(s.get_prop("pause") == "yes", "editor leaked a playback shortcut")
    click(x + 42, y + h + 23)
    wait(note, lambda d: d["bytes"] == 22, "gesture-bound divider insertion")

    def detach_notes():
        # Native toolbar positions are relative to the painted editor, in logical pixels.
        x, y, w, _ = note()["bounds"]
        click(x + w - 70, y - 63)
        wait(note, lambda d: d["bounds"][1] > y + 20, "layout menu")
        click(x + 204, y - 31)
        wait(state, lambda a: any(p["id"] == mount and p["mode"] == "window" for p in a["panels"]),
             "detached window")
        return wait(note, lambda d: d["bounds"][0] < 40, "detached editor painted")

    child = detach_notes()
    check(child["session"] == session and child["bytes"] == 22,
          f"detached notes lost session or bytes: {child}")

    def child_event(command):
        result = reply(s, f"panel-window {mount} {command}")
        check(result.endswith("true"), f"panel-window {mount} {command} failed: {result}")
        time.sleep(0.18)
    child_event("click 55 103")
    child_event("key d")
    wait(note, lambda d: d["bytes"] == 23, "detached input")
    child_event(f"key {mod}-enter")
    wait(note, lambda d: d["accepted"] == d["revision"], "detached submission")

    def reattach_notes():
        child_width = next(p["width"] for p in state()["panels"] if p["id"] == mount)
        child_event(f"click {max(380, child_width) - 60} 17")
        return wait(note, lambda d: d["bounds"][0] > 100, "reattachment")

    reattach_notes()
    for edge, tx, ty in [("left", 12, 300), ("top", 510, 13),
                         ("bottom", 510, height - 12), ("right", width - 12, 300)]:
        x, y, w, h = note()["bounds"]
        drag(x + 28, y - 63, tx, ty)
        wait(state, lambda a: a["panels"][0]["edge"] == edge, edge)
        check(note()["session"] == session, f"session changed after docking to {edge}")
    x, y, w, h = note()["bounds"]
    drag(x - 18, y + 25, x - 90, y + 25)
    wait(note, lambda d: d["bounds"][2] > w + 40, "resize splitter")
    x, y, w, h = note()["bounds"]
    drag(x + 30, y - 63, 480, 300)
    wait(state, lambda a: a["panels"][0]["mode"] == "float", "floating")
    s.resize(550, 405)
    wait(note, lambda d: d["bounds"][0] + d["bounds"][2] <= 550, "responsive clamp")
    s.resize(width, height)
    x, y, w, h = note()["bounds"]
    drag(x + 30, y - 63, width - 8, 340)
    wait(note, lambda d: d["bounds"][0] > 650, "dock again")
    s.send("mpv seek 2 absolute+exact")
    s.send("panel-open example.text-preview text-preview")
    s.wait_for("[iris/control] panel-state ")

    def output():
        return next((d for d in state()["docs"] if d["mount"] not in (mount, 0)), None)
    other = wait(output, lambda d: d and d["revision"] == 1 and d["bounds"][2] > 0, "output")
    check(any(d["mount"] == 0 for d in state()["docs"]), "missing sidebar session")
    ox, oy, _, _ = other["bounds"]
    click(ox + 15, oy - 58)
    wait(output, lambda d: d["revision"] == 2 and d["bytes"] > other["bytes"], "append")
    click(ox + 75, oy - 58)
    wait(output, lambda d: d["revision"] == 3, "splice")
    check(note()["session"] == session and note()["bytes"] == 23,
          "output panel edits disturbed notes session")
    x, y, w, h = note()["bounds"]
    expected_ids = {mount, other["mount"]}
    # The same mount must survive collapse and becoming an inactive tab.
    click(x + w - 32, y - 63)
    wait(state, lambda a: any(p["id"] == mount and p["collapsed"] for p in a["panels"]), "collapse")
    s.send("panel-open example.notes notes")
    wait(state, lambda a: {p["id"] for p in a["panels"]} == expected_ids
         and not any(p["collapsed"] for p in a["panels"]), "expand")
    # The model may have expanded before the next native frame is painted.
    time.sleep(0.25)
    drag(x + 30, y - 63, 500, height - 8)
    wait(state, lambda a: {p["id"] for p in a["panels"]} == expected_ids
         and all(p["edge"] == "bottom" for p in a["panels"]), "tab group")
    tabbed = wait(note, lambda d: d["bounds"][1] > height / 2, "tab contents")
    tx, ty, _, _ = tabbed["bounds"]
    # Tabs replace the title and keep mount order: the notes tab, then the output tab.
    click(tx + 85, ty - 63)
    wait(state, lambda a: a["panels"][-1]["id"] == other["mount"], "switch tab")
    check(output()["revision"] == 3, "output panel revision changed on tab switch")
    click(tx + 18, ty - 63)
    wait(state, lambda a: a["panels"][-1]["id"] == mount, "return to editor")
    time.sleep(0.18)
    drag(tx + 18, ty - 63, width - 8, 300)
    wait(note, lambda d: d["bounds"][0] > 650, "leave group")
    check(note()["session"] == session and note()["bytes"] == 23,
          "leaving tab group altered notes session")
    x, y, w, h = note()["bounds"]
    click(x + w + 1, y - 63)
    wait(state, lambda a: len(a["panels"]) == 1, "close editor")
    mount = open_notes()
    restored = wait(note, lambda d: d and d["bytes"] == 23 and d["bounds"][2] > 0, "reload saved note")
    check(restored["session"] != session and restored["bounds"][2] == w,
          f"reopened notes had wrong session or width: {restored}")
    # The output is still visible in the player. Tab in the one-field child
    # must keep its own input mounted in the child's dispatch tree.
    detach_notes()
    child_event("click 55 103")
    child_event("key tab")
    check(note()["focused"], "Tab left the detached editor for the player")
    child_event("key shift-tab")
    check(note()["focused"], "Shift-Tab left the detached editor for the player")
    child_event("key e")
    wait(note, lambda d: d["bytes"] == 24, "detached input after Tab and Shift-Tab")
    x, y, w, h = reattach_notes()["bounds"]
    click(x + 20, y + 12)
    key("f")
    wait(note, lambda d: d["bytes"] == 25, "input after reattachment")
    click(x + w + 1, y - 63)
    wait(state, lambda a: a["confirm"], "dirty close guard")
    check(note()["bytes"] == 25, "dirty close guard dropped draft bytes")
    key("escape")
    wait(state, lambda a: not a["confirm"], "cancel dirty close")
    wait(note, lambda d: d and d["focused"] and d["bytes"] == 25, "editor focus after cancellation")
    key("space")
    wait(note, lambda d: d["bytes"] == 26, "first key edits the retained draft")
    check(s.get_prop("pause") == "yes", "Space escaped the close confirmation")
    key(f"{mod}-enter")
    wait(note, lambda d: d["accepted"] == d["revision"], "save after cancellation")
    click(x + w + 1, y - 63)
    wait(state, lambda a: not a["confirm"] and len(a["panels"]) == 1, "close saved draft")
    mount = open_notes()
    wait(note, lambda d: d and d["bytes"] == 26, "saved draft on reopen")
    print("PASS: input, submission, undo, detach/edit/reattach, 4 edges, resize, float, "
          "seek, simultaneous output, sidebar, collapse, tabs, reload, cancel closing and save")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=Path("target/debug/iris"))
    parser.add_argument("--examples", type=Path, default=Path("target/plugin-v2/examples"))
    parser.add_argument("--constrained", action="store_true", help="Only check constrained splitters")
    args = parser.parse_args()
    try:
        driver["require_frozen_checkout"]("test-panel-windows.py")
    except ValueError as error:
        parser.error(str(error))
    with tempfile.TemporaryDirectory() as tmp:
        movie = Path(tmp) / "sample.mp4"
        subprocess.run(["ffmpeg", "-v", "error", "-nostdin", "-f", "lavfi", "-i",
                        "testsrc2=duration=30:size=480x270:rate=24", "-an", "-c:v", "libx264",
                        "-preset", "ultrafast", str(movie)], check=True)
        movie.with_name("z-study.mp4").write_bytes(movie.read_bytes())
        constrained_panels(args.bin.resolve(), movie)
        if args.constrained:
            return
        with Session(args.bin.resolve()) as session:
            native_panels(session, movie)
            driver["close_last_window"](session, "native-panels")
        with Session(args.bin.resolve()) as session:
            exercise(session, args.examples, movie)
            driver["close_last_window"](session, "wasm-panels")


if __name__ == "__main__":
    main()
