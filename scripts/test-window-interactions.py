#!/usr/bin/env python3
"""Drive real GPUI windows and libmpv with temporary settings and synthetic media.

Run with --bin target/debug/iris. Requires ffmpeg and the wasm32-unknown-unknown
Rust target. --sweep N and --covers N run separate workloads for comparing
resource use across builds. They do not impose hardware-dependent memory gates.
--inline-focus only requires a devtools build with the bundled WebDAV plugin.
"""

from __future__ import annotations

import argparse
from contextlib import suppress
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from itertools import product
import json
import math
import os
from pathlib import Path
import re
import runpy
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import zipfile
from threading import Event, Thread
import time

SCRIPTS = Path(__file__).resolve().parent
ui = runpy.run_path(str(SCRIPTS / "plugin-ui-harness.py"))
subtitle_fixtures = runpy.run_path(str(SCRIPTS / "tests" / "subtitle_fixtures.py"))
IrisHarnessSession = ui["IrisHarnessSession"]
MOD = "cmd" if sys.platform == "darwin" else "ctrl"
DURATION = 100
COVERS = 112


def check(ok, message):
    if not ok:
        raise AssertionError(message)


def wait(read, predicate, description, timeout=6.0, *, interval=0.02):
    end = time.monotonic() + timeout
    while True:
        state = read()
        if predicate(state):
            return state
        if time.monotonic() >= end:
            raise AssertionError(f"waiting for {description}, last observation {state}")
        time.sleep(interval)


def reply(session, command):
    prefix = "[iris/control] " + command.split()[0] + " "
    session.send(command)
    return session.wait_for(prefix)[1][len(prefix):]


def close_last_window(session, case, *, timeout=12, shortcut=None):
    if shortcut:
        key(session, shortcut)
    else:
        check(reply(session, "close-window") == "ok", f"{case} close-window failed")
    try:
        code = session.proc.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        raise AssertionError(f"{case} shutdown timed out after {timeout}s") from None
    check(code == 0, f"{case} shutdown failed: exit code {code} (0x{code & 0xffffffff:08X})")


def interaction(session):
    return json.loads(reply(session, "interaction"))


def open_private_photo(session, path):
    # A private profile deliberately refuses path queries. Start with an empty
    # window and observe completion of its one new load instead.
    initial = interaction(session)
    check(initial["privacy"] and not initial["media_ready"], "expected an empty private window")
    session.send(f"open {path}")
    wait(lambda: interaction(session), lambda state: (
        state["photo_generation"] > initial["photo_generation"] and state["media_ready"]
        and state["privacy"] and state["photo_native"] and not state["photo_upgrading"]
    ), "private photo")
    check(reply(session, f"photo-path-matches {path}") == "false", "private path exposed")


def focus_test_window(session):
    # An occluded macOS window can change model state without painting a new frame.
    def activate():
        reply(session, "focus-window 0")
        return reply(session, "window-visibility")

    wait(activate, lambda v: v in ("visible", "shown"), "visible test window", interval=0.4)


def show_test_window(session):
    focus_test_window(session)
    if " top=true " not in session.query_ui_line():
        key(session, "t")
    check(" top=true " in session.query_ui_line(), "test window is not pinned")


def read_photo_marks(session, path):
    # A Python reader can deny the atomic replacement on Windows, and can
    # itself be denied access mid-replacement. Observe the writer's completion
    # through the control channel, then make a single independent disk read.
    def committed(state):
        controls = state["photo_culling"]
        return state["media_ready"] and controls is not None and not controls["busy"]

    wait(lambda: interaction(session), committed, "photo annotation writer to finish")
    return json.loads(path.read_text(encoding="utf-8"))


def key(session, stroke):
    check(session.send_key(stroke), f"unhandled keystroke {stroke}")


def settings_window(session):
    return wait(lambda: reply(session, "settings-window id"), lambda r: r != "missing",
                "native Settings window")


def close_settings(session):
    check(reply(session, "settings-window key escape") == "key true", "Settings Esc")
    wait(lambda: reply(session, "settings-window id"), lambda r: r == "missing", "Settings close")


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
    key(session, f"{MOD}-,")
    child = settings_window(session)
    for offset, expected in enumerate(("no", "yes"), 1):
        key(session, "space")
        wait(lambda: session.get_prop("pause"), lambda value: value == expected,
             f"mpv pause={expected}")
        state = interaction(session)
        check(state["pause_dispatches"] == count + offset and state["query_chars"] == 0, state)
    check(settings_window(session) == child, "player shortcuts dismissed Settings")
    # A player-side reset removes the focused font field from the child's dispatch tree.
    check(reply(session, f"settings-window key {MOD}-2") == "key true", "Appearance tab")
    check(reply(session, "settings-window key tab") == "key true", "focus UI font")
    check(reply(session, "settings-window key left") == "key true", "font field owns input")
    key(session, "secondary-alt-shift-r")
    check(reply(session, "settings-window key tab") == "key true", "refocus font after player reset")
    check(reply(session, "set_theme daylight") == "daylight ok", "set a non-default theme")
    check(session.query_ui_json()["theme_id"] == "daylight", "expected Daylight before reset")
    check(reply(session, "settings-window key secondary-alt-shift-r") == "key true",
          "Settings did not handle Reset Appearance")
    wait(session.query_ui_json, lambda s: s["theme_id"] == "graphite", "reset owner theme")
    close_settings(session)
    show_test_window(session)  # Reset Appearance also clears Always on Top.
    return {"text": "p a", "pause_commands_typing": 0, "pause_commands_after_escape": 2}


def video_rect(session):
    match = re.search(r"video_rect=Some[(](\[[^]]+\])[)]", reply(session, "state"))
    return json.loads(match[1]) if match else None


def check_playlist_end(session, x, last, queue, expected):
    """Observe one loaded row from the paused seek through natural keep-open EOF."""
    saved = json.loads(queue.read_text(encoding="utf-8"))
    check([item["title"] for item in saved["items"]] == expected, "unexpected manual queue before playback")
    before = interaction(session)

    def opened():
        state = interaction(session)
        check(state["window_id"] == before["window_id"], "wrong window opening the last row")
        if state["committed_generation"] != before["committed_generation"] and session.media_is_ready(last):
            return state["committed_generation"]
        return None

    check(reply(session, f"double-click {x} 256") != "failed", "double-click last row")
    generation = wait(opened, lambda g: g is not None, "new load of last queue row")

    def same_row():
        state = interaction(session)
        check(state["window_id"] == before["window_id"], "queue playback changed window")
        check(state["committed_generation"] == generation, "queue playback changed generation")
        check(state["media_ready"], "queue playback lost readiness")
        check(at_path(session, last), "queue playback changed path")

    def sample():
        # Property reads are separate round trips. Reject a mixed observation.
        same_row()
        point = dict(pause=session.get_prop("pause"), seeking=session.get_prop("seeking"),
                     pos=number(session, "time-pos"), eof=session.get_prop("eof-reached"))
        same_row()
        return point

    def paused(point):
        check(point["eof"] != "yes", "EOF before resume")
        return point["pause"] == "yes" and point["eof"] == "no"

    same_row()
    check(session.pause_playback(), "pause last row")
    wait(sample, paused, "pause baseline")
    # At 4 fps leave twelve frames to observe playback after seek completion.
    target = DURATION - 3
    check(reply(session, f"mpv seek {target} absolute+exact").endswith(" ok"), "seek near end")
    landed = wait(sample, lambda p: paused(p) and p["seeking"] == "no" and p["pos"] is not None
                  and abs(p["pos"] - target) <= 0.25, "settled seek before EOF")["pos"]
    check(reply(session, "mpv set pause no").endswith(" ok"), "resume queue playback")
    playing = []

    def finished(point):
        pos = point["pos"]
        if point["eof"] == "yes":
            check(playing, "EOF without observed resume")
            check(len(playing) >= 2 and playing[-2] > landed, "EOF without clock progression")
            return (point["pause"] == "yes" and point["seeking"] == "no" and pos is not None
                    and DURATION - 0.5 <= pos <= DURATION + 0.25
                    and " paused=true " in reply(session, "state"))
        if point["eof"] == "no" and point["pause"] == point["seeking"] == "no" and pos is not None:
            check(pos >= (playing[-1] if playing else landed), "queue playback clock reversed")
            if not playing or pos > playing[-1]:
                playing.append(pos)
        return False

    end = wait(sample, finished, "playing clock and natural queue end")
    check(f"queue={len(expected)} " in session.query_ui_line(), "manual queue length changed at EOF")
    check(json.loads(queue.read_text(encoding="utf-8")) == saved, "manual queue changed at EOF")
    check(finished(sample()), "last row left EOF during queue checks")
    return dict(window=before["window_id"], generation=generation, landed_s=landed,
                samples=len(playing), playing_s=[playing[0], playing[-1]], eof_s=end["pos"])


def check_playlist_drop(session, movie):
    """Drop from keyboard modality into the standard 1080x680 playlist layout."""
    focus_test_window(session)
    if session.query_ui_json()["directory_open"]:
        key(session, "tab")
    key(session, "tab")
    reply(session, "sidebar playlist")
    session.resize(1080, 680)
    rect = wait(lambda: video_rect(session), lambda r: r and r[0] > 0 and abs(r[0] + r[2] - 1080) < 2,
                "left sidebar at standard width")
    x = int(rect[0] / 2)
    queue = session.private_dir / "queue.json"
    expected = []
    # Blank space appends. The first queue row follows Now Playing and the queue heading.
    for name, y, index in (("first clip.mp4", 315, 0), ("second clip.mp4", 224, 0),
                           ("third clip.mp4", 272, 2)):
        path = session.private_dir / name
        shutil.copyfile(movie, path)
        for phase in ("start", "move", "submit"):
            suffix = f" {path}" if phase == "start" else ""
            check(reply(session, f"drop-file {phase} {x} {y}{suffix}") == "ok", phase)
            if phase != "submit":
                time.sleep(0.1)
        expected.insert(index, name)
        wait(session.query_ui_line, lambda line: f"queue={len(expected)} " in line, "drop into playlist")
        check(len(json.loads(reply(session, "windows"))) == 1, "playlist drop opened another window")
        check(session.get_prop("pause") == "yes", "playlist drop interrupted playback")
        saved = [item["title"] for item in json.loads(queue.read_text(encoding="utf-8"))["items"]]
        check(saved == expected, f"unexpected queue order {saved}")
    # Auto-continue source section starts collapsed so users only see their manual queue.
    check(not interaction(session)["playlist_upcoming_expanded"],
          "auto-continue source list should start collapsed")
    # Move the first row after the last row and back, without playing it.
    for start, end, offset in ((224, 304, -1), (296, 224, 1)):
        # File resolution updates the queue before GPUI paints its new row keys.
        # Enter the source row and wait for its hit targets before pressing.
        before = session.query_ui_json()["renders"]
        session.move_mouse(x, start)
        wait(session.query_ui_json, lambda row: row["renders"] > before, "painted queue row")
        for command, y in (("drag-start", start), ("drag-move", start + 6),
                           ("drag-move", end), ("drag-end", end)):
            check(reply(session, f"{command} {x} {y}") != "failed", command)
            time.sleep(0.08)
        expected = expected[-offset:] + expected[:-offset]
        saved = [item["title"] for item in json.loads(queue.read_text(encoding="utf-8"))["items"]]
        check(saved == expected, f"unexpected order after drag {saved}")
        check(session.get_prop("pause") == "yes", "reorder interrupted playback")
    # Extend through two extra rows, then toggle the anchor off. Delete must
    # remove exactly those two entries, preserving the original three and files.
    extras = ["fourth clip.mp4", "fifth clip.mp4"]
    for index, name in enumerate(extras, 4):
        path = session.private_dir / name
        shutil.copyfile(movie, path)
        for phase in ("start", "move", "submit"):
            suffix = f" {path}" if phase == "start" else ""
            check(reply(session, f"drop-file {phase} {x} 400{suffix}") == "ok", phase)
            time.sleep(0.1)
        wait(session.query_ui_line, lambda line: f"queue={index} " in line, "append to playlist")
    def saved_titles():
        return [item["title"] for item in json.loads(queue.read_text(encoding="utf-8"))["items"]]

    wait(saved_titles, lambda titles: titles == expected + extras, "extra queue entries")
    for action, y in (("click", 288), ("shift-click", 352), ("toggle-click", 288)):
        check(reply(session, f"{action} {x} {y}") != "failed", action)
        time.sleep(0.15)
    key(session, "delete")
    wait(saved_titles, lambda titles: titles == expected, "remove selected playlist entries")
    check(all((session.private_dir / name).exists() for name in extras), "bulk delete removed files")
    check(session.get_prop("pause") == "yes", "multiselect interrupted playback")
    # Wait for fresh row keys after the persisted queue changes.
    before = session.query_ui_json()["renders"]
    session.move_mouse(x, 224)
    wait(session.query_ui_json, lambda row: row["renders"] > before, "painted after bulk removal")
    # Single-click selects a manual queue row and decodes its first frame without playing it.
    reply(session, f"click {x} 224")
    wait(lambda: interaction(session),
         lambda s: s["playlist_selected_slot"] == 0 and s["playlist_preview_ready"],
         "single-click playlist selection and first-frame preview")
    check(session.get_prop("pause") == "yes", "single-click interrupted playback")
    # Delete must NOT remove from the manual queue while a modal / text input owns focus.
    key(session, f"{MOD}-p")
    wait(lambda: interaction(session), lambda s: s["palette_open"] and s["palette_focus"],
         "command palette open over selected playlist")
    session.send_key("delete")
    key(session, "escape")
    wait(lambda: interaction(session), lambda s: not s["palette_open"], "command palette closed")
    check([item["title"] for item in json.loads(queue.read_text(encoding="utf-8"))["items"]] == expected,
          "Delete inside command palette mutated manual queue")
    # Delete removes ONLY the selected entry from the manual queue (never from disk) and advances.
    removed_path = session.private_dir / expected[0]
    key(session, "delete")
    expected.pop(0)
    wait(session.query_ui_line, lambda line: f"queue={len(expected)} " in line, "delete from playlist")
    check(removed_path.exists(), "Delete removed media file from disk")
    saved = [item["title"] for item in json.loads(queue.read_text(encoding="utf-8"))["items"]]
    check(saved == expected, f"unexpected queue after delete {saved}")
    wait(lambda: interaction(session),
         lambda s: s["playlist_selected_slot"] == 0 and s["playlist_preview_ready"],
         "selection advanced after delete")
    last = session.private_dir / expected[-1]
    completion = check_playlist_end(session, x, last, queue, expected)
    # Deleting the currently playing last row works cleanly and retreats selection to the previous item.
    # NowPlaying section collapses once the manual queue owns playback, so row 1 ("third clip.mp4") is at y=192.
    reply(session, f"click {x} 192")
    wait(lambda: interaction(session),
         lambda s: s["playlist_selected_slot"] == 1 and s["playlist_preview_ready"],
         "select currently playing last queue row")
    key(session, "delete")
    expected.pop()
    wait(session.query_ui_line, lambda line: f"queue={len(expected)} " in line, "delete playing last row")
    check(last.exists(), "Delete removed playing media file from disk")
    wait(lambda: interaction(session),
         lambda s: s["playlist_selected_slot"] == 0 and s["playlist_preview_ready"],
         "selection retreated to previous row after deleting last row")
    return {"queue": expected, "windows": 1, "manual_eof": completion, "single_click_preview": True,
            "multiselect": True, "delete_hotkey": True, "delete_playing_last": True, "upcoming_collapsed": True}


def check_search_focus(session):
    """Exercise the real dispatch path, including the rendered menu hit targets."""
    pause_count = interaction(session)["pause_dispatches"]

    def focus(owner, **expected):
        handles = ("search", "overlay", "palette", "form", "viewport")
        expected.update({name + "_focus": name == owner for name in handles})
        current = wait(lambda: interaction(session),
                       lambda row: all(row[k] == v for k, v in expected.items()),
                       f"{owner} to own focus with {expected}")
        check(current["pause_dispatches"] == pause_count, current)

    def append(text):
        focus("search", context_menu_scene=False)
        key(session, text[-1])
        line = session.query_ui_line()
        check(f'search_open=true search_q="{text}"' in line, line)

    def open_menu():
        x, y, width, height = wait(lambda: video_rect(session),
                                   lambda r: r and min(r[2:]) > 0, "viewport bounds")
        result = reply(session, f"right-click {x + width / 2:.1f} {y + height / 2:.1f}")
        check(result != "failed", "viewport right-click failed")
        focus("overlay", context_menu_scene=True)
        return x, y, width, height

    key(session, f"{MOD}-f")
    append("a")
    open_menu()
    key(session, "down")
    key(session, "escape")
    append("ab")

    key(session, f"{MOD}-,")
    child = settings_window(session)
    focus("search")
    key(session, f"{MOD}-,")
    check(settings_window(session) == child, "reopening Settings created another window")
    check(reply(session, f"settings-window key {MOD}-3") == "key true", "Settings tab shortcut")
    close_settings(session)
    append("abc")

    key(session, f"{MOD}-p")
    focus("palette", palette_open=True)
    key(session, "space")
    key(session, "escape")
    append("abcd")

    # A plugin discovery refresh must also leave a built-in dialog alone.
    key(session, f"{MOD}-u")
    focus("form", dialog_open=True)
    check(reply(session, "refresh-plugin-modal") == "true", "modal refresh was not consumed")
    focus("form", dialog_open=True)
    key(session, "space")
    key(session, "escape")
    append("abcde")

    header = wait(session.query_ui_json, lambda s: s["bounds"]["presets"], "preset trigger")
    click(session, header["bounds"]["presets"])
    wait(lambda: reply(session, "state"), lambda s: "popover=Some(Presets)" in s, "preset menu")
    focus("overlay")
    key(session, "escape")
    append("abcdef")

    x, y, width, height = open_menu()
    result = reply(session, f"click {x + width / 8:.1f} {y + height / 2:.1f}")
    check(result != "failed", "context menu backdrop click failed")
    append("abcdefg")

    # The next two Esc presses must clear, then close, the original search.
    key(session, "escape")
    focus("search")
    check('search_open=true search_q=""' in session.query_ui_line(), "search was not cleared")
    key(session, "escape")
    focus("viewport")
    check("search_open=false" in session.query_ui_line(), "search stayed open")
    check(session.get_prop("pause") == "yes", "space leaked into playback")
    # Clicking empty space in the docked sidebar or its header must leave text
    # entry without discarding the active filter, even though both eat the press.
    x, y, _, height = wait(lambda: video_rect(session), lambda r: r and r[0] > 0,
                            "left sidebar beside viewport")
    for click_y in (y + height * 0.75, y + 17):
        key(session, f"{MOD}-f")
        append("z")
        reply(session, f"click {x / 2:.1f} {click_y:.1f}")
        focus("viewport")
        check('search_open=true search_q="z"' in session.query_ui_line(), "filter lost on blur")
        key(session, "escape")
        key(session, "escape")
        focus("viewport")
    # Enter on a matching media row gives shortcuts back to the player.
    key(session, f"{MOD}-f")
    append("c")
    key(session, "down")
    focus("search", search_row_selected=True)
    key(session, "left")
    focus("search", search_row_selected=False)
    key(session, "down")
    focus("search", search_row_selected=True)
    key(session, "enter")
    focus("viewport")
    key(session, "escape")
    key(session, "escape")
    check("search_open=false" in session.query_ui_line(), "search stayed open after playback")
    return {"search_text": "abcdefg", "pause_commands_typing": 0}


def check_rapid_window_turnover(session):
    """Queue real shortcuts without waiting for the async open between them."""
    reply(session, "focus-window 0")
    wait(lambda: interaction(session), lambda s: s["viewport_focus"], "initial keyboard focus")
    session.send("key cmd-n")
    session.send("key cmd-w")
    for stroke in ("cmd-n", "cmd-w"):
        _, line = session.wait_for(f"[iris/control] key {stroke} ")
        check("handled=true" in line, line)
    # Either window can win the race. A missing window or a stopped plugin host is a failure.
    remaining = wait(lambda: json.loads(reply(session, "windows")), lambda r: len(r) == 1,
                     "one window after concurrent open and close")
    return remaining[0]["id"]


def open_account_settings(session):
    key(session, f"{MOD}-,")
    settings_window(session)
    check(reply(session, f"settings-window key {MOD}-1") == "key true", "General tab")

    def open_page():
        switches = interaction(session)["telemetry_controls"]
        if not all(switches):
            # Center of the middle sub-tab in the standard-size Settings window.
            check(reply(session, "settings-window click 450 33") == "pointer true", "Account tab")
        return switches

    return wait(open_page, all, "account settings", interval=0.2)


def check_account_settings(binary, log):
    """Exercise both telemetry switches across two windows in a disposable profile."""
    profile = tempfile.TemporaryDirectory(prefix="iris-account-")
    with profile as folder:
        settings = Path(folder) / "settings.conf"
        settings.write_text("locale=zh-CN\nui_size=standard\nauto_update=off\n", encoding="utf-8")

        def preferences():
            return dict(re.findall(r"(?m)^(telemetry_(?:enabled|errors))\s*=\s*(true|false)",
                                   settings.read_text(encoding="utf-8")))

        with IrisHarnessSession(binary, profile=profile, log_path=log) as session:
            focus_test_window(session)
            primary = interaction(session)["window_id"]
            check(reply(session, "new-window") == "ok", "new window failed")
            secondary = wait(lambda: interaction(session)["window_id"], lambda w: w != primary,
                             "second account window")
            _, errors = open_account_settings(session)
            click(session, errors, target="settings-window ")
            wait(preferences, lambda p: p == {"telemetry_enabled": "true", "telemetry_errors": "false"},
                 "error opt-out without disabling active counts")
            close_settings(session)
            focus_window(session, primary)
            activity, _ = open_account_settings(session)
            click(session, activity, target="settings-window ")
            off = {"telemetry_enabled": "false", "telemetry_errors": "false"}
            wait(preferences, lambda p: p == off, "telemetry opt-out")
            close_settings(session)
            focus_window(session, secondary)
            _, errors = open_account_settings(session)
            click(session, errors, target="settings-window ")
            close_settings(session)
            check(reply(session, "close-window") == "ok", "close secondary window")
            wait(lambda: json.loads(reply(session, "windows")),
                 lambda r: len(r) == 1 and r[0]["id"] == primary, "one surviving window")
            close_last_window(session, "account", shortcut="cmd-w" if sys.platform == "darwin" else None)
        check(preferences() == off, "disabled control or shutdown changed the saved opt-out")
        return preferences()


def new_player(session):
    existing = {r["id"] for r in json.loads(reply(session, "windows"))}
    check(reply(session, "new-window") == "ok", "new window failed")
    return wait(lambda: interaction(session), lambda s: s["active"] and s["window_id"] not in existing,
                "new player received input")["window_id"]


def close_player(session, window_id):
    def close_if_active():
        focus_window(session, window_id)
        # macOS can still be activating the successor of a previously closed
        # player. No close occurs unless the target is active at dispatch.
        return reply(session, f"close-window {window_id}")

    wait(close_if_active, lambda status: status == "ok", f"close active player {window_id}")
    wait(lambda: json.loads(reply(session, "windows")),
         lambda rows: all(r["id"] != window_id for r in rows), "closed player removed")
    wait(lambda: interaction(session), lambda s: s["active"], "surviving player active")


def open_settings_tab(session, index):
    key(session, f"{MOD}-,")
    settings_window(session)
    check(reply(session, f"settings-window key {MOD}-{index}") == "key true",
          f"could not select Settings tab {index}")


def click_setting(session, control, option=0, count=1):
    bounds = wait(lambda: interaction(session)["settings_controls"][control], bool,
                  f"painted Settings control {control}")
    width = bounds["w"] / count
    click(session, dict(bounds, x=bounds["x"] + option * width, w=width), target="settings-window ")


def check_shared_preferences(binary, log):
    """Observe real serial inputs separately from two controlled edits in one GPUI update."""
    results = {}
    for first in ("primary", "secondary"):
        profile = tempfile.TemporaryDirectory(prefix="iris-shared-")
        with profile as root:
            root = Path(root)
            settings = root / "settings.conf"
            settings.write_text("auto_update=off\nlocale=zh-hans\nui_size=standard\nfuture_key=keep\n",
                                encoding="utf-8")

            def saved():
                return dict(re.findall(r"(?m)^(always_on_top_mode|locale|privacy_mode|future_key)\s*=\s*(\S+)",
                                       settings.read_text(encoding="utf-8")))

            def remembered():
                disk = saved()
                check(disk.get("locale") == "en" and disk.get("always_on_top_mode") == "always"
                      and disk.get("future_key") == "keep", disk)
                check(json.loads((root / "keymap.json").read_text(encoding="utf-8"))["scheme"]
                      == "mpv_classic", "lost shortcut scheme")

            with IrisHarnessSession(binary, profile=profile, log_path=log) as session:
                focus_test_window(session)
                session.resize(480, 320)
                a = interaction(session)["window_id"]
                key(session, "t")
                wait(session.query_ui_line, lambda s: " top=true " in s, "pinned A")
                check(saved()["always_on_top_mode"] == "always", "pin not saved")
                b = new_player(session)
                check(" top=false " in session.query_ui_line(), "secondary inherited actual pin")

                # One click per setting, in the standard size profile. Do not
                # assume focus requests have taken effect before sending keys.
                edits = [(b, 1, (0, 2, 3), "locale", "En"), (a, 5, (1, 1, 4), "scheme", "MpvClassic")]
                if first == "secondary":
                    edits.reverse()
                for owner, tab, at, prop, value in edits:
                    focus_window(session, owner)
                    open_settings_tab(session, tab)
                    click_setting(session, *at)
                    wait(lambda: interaction(session)[prop], lambda v: v == value, prop)
                    close_settings(session)
                    check(saved().get("always_on_top_mode") == "always", "unrelated edit lost pin")
                remembered()

                def observed(wid, locale, scheme, private):
                    state = focus_window(session, wid)
                    check((state["locale"], state["scheme"], state["privacy"]) ==
                          (locale, scheme, private), (wid, state["locale"], state["scheme"], state["privacy"]))
                    check((" top=true " if wid == a else " top=false ") in session.query_ui_line(),
                          f"window {wid} changed native pin")
                    return state["preview_epoch"]

                epochs = {wid: observed(wid, "En", "MpvClassic", False) for wid in (a, b)}
                check(reply(session, "profile export") == "true", "B backup export")
                bundle = json.loads((root / "test-backup.json").read_text(encoding="utf-8"))
                backed_up = bundle["sections"]["settings_conf"]
                check("always_on_top_mode = always" in backed_up and "locale = en" in backed_up,
                      "backup did not represent the personal baseline")

                # The second edit used to publish the first window's stale values.
                for pair, locale, scheme, private in [
                    ("zh iris", "ZhHans", "IrisDefault", False),
                    ("mpv en", "En", "MpvClassic", False),
                    ("privacy iris", "En", "IrisDefault", True),
                    ("privacy mpv", "En", "MpvClassic", False),
                ]:
                    check(reply(session, f"paired-edits {pair}") == "true", pair)
                    for wid in (a, b):
                        epoch = observed(wid, locale, scheme, private)
                        check(epoch == epochs[wid] + int(pair.startswith("privacy")),
                              (pair, wid, epochs[wid], epoch))
                        epochs[wid] = epoch
                    check(saved()["privacy_mode"] == str(private).lower(), "privacy diverged on disk")
                c = new_player(session)
                observed(c, "En", "MpvClassic", False)
                close_player(session, c)
                closing, survivor = (a, b) if first == "primary" else (b, a)
                close_player(session, closing)
                observed(survivor, "En", "MpvClassic", False)
                close_last_window(session, "preference shutdown")
            remembered()
            with IrisHarnessSession(binary, profile=profile, log_path=log) as session:
                focus_test_window(session)
                restart = interaction(session)
                check((restart["locale"], restart["scheme"], restart["privacy"]) ==
                      ("En", "MpvClassic", False), "preferences changed on restart")
                wait(session.query_ui_line, lambda s: " top=true " in s, "restored pin")
                close_last_window(session, "preference restart")
            remembered()
            results[first + "_closed_first"] = {
                "serial": [e[3] for e in edits], "single_turn_pairs": 4, "privacy_edges": 2,
                "backup": True, "restart": True,
            }
    return results


def open_audio_workbench(session, plugin):
    """Enter the local example. Consent may already have been granted in a sibling window."""
    reply(session, "workbench open " + plugin)
    state = wait(lambda: reply(session, "workbench"),
                 lambda v: v.startswith(("- true ", plugin + " ")), "workbench consent")
    if state.startswith("- true "):
        key(session, "enter")
    wait(lambda: reply(session, "workbench"), lambda v: v.startswith(plugin + " "), "workbench")


def example_button(session, plugin, page, button, index=0):
    def bounds():
        doc = workbench_document(session)
        if doc["page"] == page and doc["active_workbench"] == plugin:
            rows = [b["bounds"] for b in doc["buttons"] if b["id"] == button
                    and b["bounds"] and not b["disabled"]]
            if len(rows) > index:
                return rows[index]

    return wait(bounds, bool, f"painted {page} {button} #{index}")


def audio_series(session, expected):
    return wait(lambda: json.loads(reply(session, "workbench-catalog")),
                lambda r: r["ready"] and r["entries"] == expected, f"loaded {expected} episodes")


def check_catalog_navigation(binary, package, log):
    """The same poster can open a series in its own Pages or in a parent Pages."""
    result = check_catalog_windows(binary, package, log, home_page="home")
    with tempfile.TemporaryDirectory(prefix="iris-nested-pages-") as folder:
        nested = Path(folder) / package.name
        with zipfile.ZipFile(package) as source, zipfile.ZipFile(nested, "w") as target:
            for name in source.namelist():
                content = source.read(name)
                if name == "assets/series.json":
                    view = json.loads(content)
                    home = view["children"][0]
                    check(home["id"] == "home", "expected virtual audio home")
                    home["id"] = "library"
                    view["children"][0] = {"kind": "pages", "id": "home", "start": "library",
                                           "children": [home]}
                    content = json.dumps(view).encode()
                target.writestr(name, content)
        # A nested home has two visible containers, so there is no single page ID.
        result["nested"] = check_catalog_windows(binary, nested, log, home_page=None)
    return result


def check_catalog_windows(binary, package, log, *, home_page):
    """Back to the same item and scroll offset with an independent browse in a second player."""
    plugin = "example.virtual-audio"
    profile = tempfile.TemporaryDirectory(prefix="iris-navigation-")
    with profile as folder:
        (Path(folder) / "settings.conf").write_text(
            "auto_update=off\naudio_device=null\nmuted=true\n", encoding="utf-8")
        with IrisHarnessSession(binary, profile=profile, log_path=log) as session:
            def nav():
                return json.loads(reply(session, "workbench-navigation"))

            def button(page, name, index=0):
                return example_button(session, plugin, page, name, index)

            def visit(index, entries):
                session.resize(780, 400)
                open_audio_workbench(session, plugin)
                poster = button(home_page, "poster", index)
                if index:
                    x = poster["x"] + poster["w"] / 2
                    y = poster["y"] + poster["h"] / 2
                    check(reply(session, f"wheel {x} {y} -4") == "ok", "scroll posters")
                    wait(nav, lambda r: r["y"] and r["y"] > 50, "poster page scrolled")
                    wait(lambda: button(home_page, "poster", index),
                         lambda b: b["y"] < poster["y"] - 50, "scrolled poster hit target")
                origin = nav()
                click(session, button(home_page, "poster", index))
                button("series", "back")
                audio_series(session, entries)
                detail = wait(nav, lambda n: n["current"] and n["back"] == 1, "series identity")
                return origin["y"], detail["current"]

            def back_to(index, offset, previous):
                click(session, button("series", "back"))
                button(home_page, "poster", index)
                restored = wait(nav, lambda n: n["back"] == 0 and n["forward"] == 1
                                and n["focus"] and n["focus"][1] == index and n["y"] is not None
                                and abs(n["y"] - offset) < 1, "restored focus and scroll position")
                check(previous in {v["id"] for v in restored["visits"]}, "forward visit was reclaimed")
                row = next(v for v in restored["visits"] if v["id"] == restored["focus"][0])
                check(row["n"] > index and row["selected"] == row["focus"] == row["anchor"] == index,
                      f"restored cursor does not match the focused button {row}")
                return restored

            focus_test_window(session)
            session.install_dev_plugin(package, expected_plugin_id=plugin)
            a = interaction(session)["window_id"]
            offset, detail_a = visit(1, 1000)
            b = new_player(session)
            peer_offset, detail_b = visit(0, 397)
            focus_window(session, a)
            audio_series(session, 1000)
            check(nav()["current"] == detail_a, "peer replaced the first window's series")
            home = back_to(1, offset, detail_a)
            key(session, "enter")
            button("series", "back")
            audio_series(session, 1000)
            check("fullscreen=false" in reply(session, "state"), "Enter reached the player")
            reopened = wait(nav, lambda n: n["back"] == 1 and n["forward"] == 0, "history branch")
            check(reopened["current"] and (reopened["current"] == detail_a or
                  detail_a not in {v["id"] for v in reopened["visits"]}), "unreferenced forward visit")
            focus_window(session, b)
            audio_series(session, 397)
            check(nav()["current"] == detail_b, "keyboard activation leaked into second player")
            back_to(0, peer_offset, detail_b)
            close_player(session, b)
            focus_window(session, a)
            audio_series(session, 1000)
            close_last_window(session, "workbench navigation")
        return {"restored_row": home["focus"][1], "scroll_before": offset, "scroll_after": home["y"],
                "after_enter": 1000, "independent_window": 397, "forward_retained": True}


def check_preset_guard(binary, package, log):
    """Run two independent PCM sources in a disposable profile, then change one preset."""
    profile = tempfile.TemporaryDirectory(prefix="iris-preset-")
    first, second = "example.virtual-audio", "example.second-audio"
    with profile as folder:
        root = Path(folder)
        settings = root / "settings.conf"
        settings.write_text("auto_update=off\nsimultaneous_playback=true\naudio_device=null\n"
                            "muted=true\nvolume=0\n", encoding="utf-8")
        (root / "presets.json").write_text(json.dumps([{
            "id": "no-tones", "name": "No tones", "plugins": {"disable_plugins": [first, second]},
        }]), encoding="utf-8")
        (root / "keymap.json").write_text(json.dumps({
            "scheme": "iris_default", "overrides": {"preset:no-tones": "f8"},
        }), encoding="utf-8")
        other = root / (second + ".irisplugin")
        with zipfile.ZipFile(package) as source, zipfile.ZipFile(other, "w") as copied:
            manifest = json.loads(source.read("plugin.json"))
            check(manifest["id"] == first, "expected the virtual-audio example")
            manifest.update(id=second, name="Second audio source")
            copied.writestr("plugin.json", json.dumps(manifest))
            for member in source.namelist():
                if member != "plugin.json":
                    copied.writestr(member, source.read(member))

        with IrisHarnessSession(binary, profile=profile, log_path=log) as session:
            def guard():
                default, streams, shown = reply(session, "preset-guard").split()
                return (default == "true", int(streams), int(shown))

            def pending(count):
                wait(guard, lambda v: v == (True, 1, count), f"pending {count} affected streams")
                check(not re.search(r"(?m)^active_preset\s*=\s*no-tones\s*$",
                                    settings.read_text(encoding="utf-8")), "premature preset write")
                check(session.get_prop("pause") == "yes", "paused stream was lost")

            def open_source(plugin):
                session.resize(1000, 730)
                open_audio_workbench(session, plugin)
                click(session, example_button(session, plugin, "home", "poster"))
                audio_series(session, 397)
                click(session, example_button(session, plugin, "series", "listen"))
                wait(lambda: interaction(session), lambda r: r["media_ready"], "PCM playback")
                check(session.pause_playback(), "could not pause PCM")
                wait(lambda: session.get_prop("pause"), lambda p: p == "yes", "paused PCM")
                check(reply(session, "workbench exit").startswith("- false "), "exit to player")
                wait(lambda: interaction(session), lambda r: r["viewport_focus"], "player focus")
                pending(0)

            focus_test_window(session)
            a = interaction(session)["window_id"]
            for pid, artifact in [(first, package), (second, other)]:
                session.install_dev_plugin(artifact, expected_plugin_id=pid)
            open_source(first)
            key(session, "f8")
            pending(1)
            key(session, "escape")
            pending(0)
            key(session, "f8")
            pending(1)
            b = new_player(session)
            open_source(second)
            focus_window(session, a)
            pending(1)
            key(session, "enter")
            pending(2)
            check(reply(session, "key-repeat enter") == "true", "held confirmation key missing")
            pending(2)
            focus_window(session, b)
            pending(0)
            session.resize(930, 670)
            focus_window(session, a)
            pending(2)
            key(session, "enter")
            wait(guard, lambda v: v == (False, 0, 0), "confirmed preset stops first stream")
            check(re.search(r"(?m)^active_preset\s*=\s*no-tones\s*$",
                            settings.read_text(encoding="utf-8")), "confirmed preset missing on disk")
            focus_window(session, b)
            wait(guard, lambda v: v == (False, 0, 0), "peer accepted preset stops second stream")
            close_player(session, b)
            close_last_window(session, "preset guard")
        return {"cancelled": True, "affected_before": 1, "affected_after": 2,
                "peer_preserved": True, "resized_before_commit": True,
                "held_enter_ignored": True, "both_stopped_after_commit": True, "saved": True}


def check_update_policy(binary, log, entries=("settings", "backup", "portable")):
    """Keep one local HTTP request open until the process cancels it. No installers or assets."""
    results = {}
    for entry in entries:
        profile = tempfile.TemporaryDirectory(prefix="iris-updater-")
        with profile as folder, socket.socket() as server:
            server.bind(("127.0.0.1", 0))
            server.listen()
            server.settimeout(5)
            port = server.getsockname()[1]
            root = Path(folder)
            config = root / "settings.conf"
            config.write_text("locale=zh-hans\nui_size=standard\nauto_update=off\n", encoding="utf-8")
            backup = root / "test-backup.json"
            portable = root / "test-portable"
            portable.mkdir()
            shutil.copyfile(config, portable / "settings.conf")

            def launch():
                return IrisHarnessSession(binary, profile=profile, log_path=log,
                                          safe_mode=True, updater_port=port)

            def request():
                conn, _ = server.accept()
                conn.settimeout(4)
                with conn.makefile("rb") as stream:
                    check(stream.readline().startswith(b"GET /latest.json "), "unexpected request")
                    while (line := stream.readline()) != b"\r\n":
                        check(line, "truncated update request")
                return conn

            def state(expected):
                wait(lambda: reply(session, "update-state"), lambda s: s == expected, expected)

            def saved_policy():
                # Portable import preserves the caller's original whitespace.
                return re.findall(r"(?m)^auto_update\s*=\s*(\w+)", config.read_text(encoding="utf-8"))

            def both(expected):
                for player in (a, b):
                    focus_window(session, player)
                    state(expected)

            def choose(index):
                open_settings_tab(session, 7)
                click_setting(session, 2, index, 3)
                close_settings(session)

            with launch() as session:
                focus_test_window(session)
                a = interaction(session)["window_id"]
                state("Off idle")
                check(reply(session, "profile export") == "true", "export disabled update policy")
                off = backup.read_bytes()
                b = new_player(session)
                state("Off idle")
                choose(1)
                with request() as pending:
                    both("NotifyOnly checking")
                    choose(0)
                    both("AutoDownload checking")
                    choose(1)
                    choose(1)
                    both("NotifyOnly checking")

                    # Prove the failed restore did not cancel or replace the job.
                    backup.write_bytes(b'{"schema_version":1')
                    check(reply(session, "profile restore") == "true", "dispatch malformed backup")
                    both("NotifyOnly checking")
                    check(saved_policy() == ["notify"], "bad restore wrote settings")
                    check(not select.select([pending, server], [], [], 0)[0], "task stopped or duplicated")
                    backup.write_bytes(off)
                    if entry == "settings":
                        choose(2)
                    elif entry == "backup":
                        check(reply(session, "profile restore") == "true", "dispatch backup")
                    else:
                        check(reply(session, "profile portable") == "true", "show portable import")
                        button = wait(lambda: interaction(session)["dialog_submit"], bool,
                                      "painted portable confirmation")
                        key(session, "enter")
                        check(interaction(session)["dialog_open"], "Enter bypassed overwrite confirmation")
                        click(session, button)
                        wait(lambda: interaction(session)["dialog_open"], lambda opened: not opened,
                             "portable import committed")
                    both("Off idle")
                    with suppress(ConnectionAbortedError, ConnectionResetError):
                        check(not pending.recv(1), "request remained open")
                check(saved_policy() == ["off"], "off not saved")
                check(not select.select([server], [], [], 0)[0], "unexpected second task")
                c = new_player(session)
                state("Off idle")
                close_player(session, c)

                # Off still permits one deliberate check. A repeated Off selection must
                # leave that request alone. Supply an older, asset-free manifest.
                focus_window(session, a)
                open_settings_tab(session, 7)
                click_setting(session, 3)
                close_settings(session)
                with request() as manual:
                    both("Off manual")
                    choose(2)
                    both("Off manual")
                    body = json.dumps({"schema": 1, "version": "0.0.1", "tag": "v0.0.1",
                                       "html_url": f"http://127.0.0.1:{port}/release",
                                       "assets": []}).encode()
                    manual.sendall(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: "
                                   + str(len(body)).encode() + b"\r\n\r\n" + body)
                both("Off current")
                close_player(session, b)
                close_last_window(session, "updater")
            with launch() as session:
                focus_test_window(session)
                state("Off idle")
                close_last_window(session, "update policy restart")
            check(not select.select([server], [], [], 0)[0], "unexpected extra update request")
            results[entry] = {"automatic_requests": 1, "observed_cancellations": 1,
                              "manual_checks_finished": 1, "restart": "off"}
            print(f"PASS: {entry} stopped one automatic check and allowed manual retry", flush=True)
    return results


def open_source_list(session):
    session.resize(1100, 720)
    focus_test_window(session)
    home = wait(session.query_ui_json, lambda s: (
        abs(s["window"]["w"] - 1100) <= 2 and abs(s["window"]["h"] - 720) <= 2
        and "iris.webdav" in s["installed_plugins"] and s["bounds"]["sidebar_toggle"]
    ), "bundled WebDAV and sidebar controls")
    if not home["directory_open"]:
        click(session, home["bounds"]["sidebar_toggle"])
        wait(session.query_ui_json, lambda s: s["directory_open"], "sidebar open")
    reply(session, "sidebar home")
    return wait(lambda: interaction(session), lambda s: s["add_source"], "single source provider")


def check_detached_form(session):
    """Hiding the main sidebar must not end an independent WebDAV editing session."""
    start = open_source_list(session)
    target = "panel-window files "

    def files():
        panels = json.loads(reply(session, "panel-state"))["native"]
        return next((p for p in panels if p["panel"] == "files"), None)

    def child():
        return json.loads(reply(session, target + "input"))

    def type_key(stroke):
        check(reply(session, target + "key " + stroke) == "key true", "detached input " + stroke)

    x, y, w, h = wait(files, lambda p: p and p["header"][2], "Files panel")["header"]
    reply(session, f"click {x+w-88} {y+h/2}")
    x, y, w, h = wait(files, lambda p: p["detach"][2], "detach action")["detach"]
    reply(session, f"click {x+w/2} {y+h/2}")
    x, y, w, h = wait(files, lambda p: p and p["mode"] == "window" and p["header"][1] < 8,
                      "detached Files")["header"]
    source = wait(child, lambda c: c["active"] and c["add"], "detached provider")
    click(session, source["add"], target=target)
    first = wait(child, lambda c: c["inline"] and c["field"], "detached form")
    type_key("tab")
    wait(child, lambda c: c["field"] and c["field"]["y"] > first["field"]["y"],
         "next detached field")
    type_key("a")
    type_key("b")
    wait(child, lambda c: c["chars"] == 2, "draft started in child")
    focus_test_window(session)
    wait(lambda: interaction(session), lambda i: i["active"], "parent focused")
    key(session, "tab")
    wait(session.query_ui_json, lambda u: not u["directory_open"], "parent sidebar hidden")
    pending = child()
    check(pending["inline"] and pending["chars"] == 2, f"child lost its draft {pending}")
    # Activate the native window without clicking a field to reestablish focus.
    check(reply(session, target + "focus") == "focus true", "reactivate detached panel")
    wait(child, lambda c: c["active"] and c["chars"] == 2, "return to child")
    type_key("space")
    wait(child, lambda c: c["chars"] == 3, "next key edits the child")
    type_key("backspace")
    wait(child, lambda c: c["chars"] == 2, "Backspace edits only text")
    check(interaction(session)["pause_dispatches"] == start["pause_dispatches"], "Space leaked to playback")
    check(reply(session, f"{target}click {x+w-17} {y+h/2}") == "pointer true", "close child")
    wait(lambda: reply(session, target + "id"), lambda v: v == "missing", "child is closed")
    focus_test_window(session)
    wait(lambda: interaction(session), lambda i: i["viewport_focus"] and not i["form_focus"],
         "player focus after child close")
    return {"draft_after_hide": 2, "space_then_backspace": True, "closed": True}


def check_inline_focus(session):
    """Exercise a real inline plugin form without submitting it or inspecting any field text."""
    start = open_source_list(session)
    click(session, start["add_source"])

    def field(expected=None):
        state = wait(lambda: interaction(session), lambda s: (
            s["form_focus"] and s["focused_form"] and not s["context_menu_scene"]
        ), "painted form field")
        check(state["pause_dispatches"] == start["pause_dispatches"], "click leaked to playback")
        bounds = state["focused_form"]
        check(not expected or bounds == expected, f"expected field {expected}, focused {bounds}")
        return bounds

    first = field()
    # Tab in Settings must not transfer the player's inline form to the child window.
    key(session, f"{MOD}-,")
    settings_window(session)
    check(reply(session, f"settings-window key {MOD}-5") == "key true", "Shortcuts tab")
    check(reply(session, "settings-window key tab") == "key true", "Tab in Settings")
    # Click the empty navigation rail below the tabs in the standard-size profile.
    check(reply(session, "settings-window click 80 380") == "pointer true", "Settings background")
    close_settings(session)
    field(first)
    key(session, "tab")
    second = field()
    check(second["y"] >= first["y"] + first["h"], "Tab did not focus the next input")
    key(session, "shift-tab")
    field(first)
    key(session, "a")
    layout = session.query_ui_json()
    window = layout["window"]
    sidebar = layout["shell"]["effective_sidebar_width"]
    left = sidebar if first["x"] < window["w"] / 2 else 0
    width = window["w"] - sidebar
    y = window["h"] / 4

    def open_menu():
        check(reply(session, f"right-click {left + width / 2:.1f} {y:.1f}") != "failed",
              "viewport right-click failed")
        wait(lambda: interaction(session), lambda s: (
            s["context_menu_scene"] and s["overlay_focus"] and not s["form_focus"]
        ), "menu covering the inline form")

    open_menu()
    click(session, second)
    field(second)
    before = session.query_ui_json()["renders"]
    check(reply(session, "refresh-plugin-modal") == "true", "modal refresh was not consumed")
    wait(session.query_ui_json, lambda s: s["renders"] > before, "refreshed form")
    field(second)
    key(session, "b")
    field(second)
    draft = interaction(session)["focused_chars"]
    check(draft and draft >= 1, "second field did not receive input")

    open_menu()
    key(session, "escape")
    field(second)
    check(interaction(session)["focused_chars"] == draft, "Escape lost the form draft")
    key(session, "space")
    field(second)
    check(interaction(session)["focused_chars"] == draft + 1, "Space missed the restored field")
    open_menu()
    x1, y1 = first["x"] + first["w"] / 2, first["y"] + first["h"] / 2
    check(reply(session, f"right-click {x1:.1f} {y1:.1f}") != "failed", "field right-click failed")
    field(second)
    open_menu()
    click(session, layout["bounds"]["sidebar_toggle"])
    field(second)
    check(session.query_ui_json()["directory_open"], "menu click toggled the underlying sidebar")

    before = session.query_ui_json()["renders"]
    click(session, layout["bounds"]["presets"])
    wait(lambda: interaction(session), lambda s: s["overlay_focus"], "preset popover focus")
    wait(session.query_ui_json, lambda s: s["renders"] > before, "painted preset popover")
    click(session, first)
    field(first)
    check("popover=None" in reply(session, "state"), "preset popover stayed open")

    # A refresh of the same inline form (e.g. WebDAV test result) must leave Settings alone.
    key(session, f"{MOD}-,")
    settings_window(session)
    check(reply(session, f"settings-window key {MOD}-2") == "key true", "Appearance tab")
    check(reply(session, "settings-window key tab") == "key true", "focus UI font")
    wait(lambda: interaction(session), lambda s: not s["form_focus"], "player releases form focus")
    check(reply(session, "refresh-plugin-modal") == "true", "modal refresh was not consumed")
    check(reply(session, "settings-window key left") == "key true", "font focus after form refresh")
    check(reply(session, "settings-window key escape") == "key true", "blur font field")
    close_settings(session)
    return {"single_click": True, "field_after_refresh": 2, "escape_and_backdrop": True,
            "typing_after_menu": True,
            "right_click_preserved_focus": True, "popover_switch": True}


def click(session, bounds, *, target=""):
    check(bounds and min(bounds["w"], bounds["h"]) > 0, f"missing hit target {bounds}")
    x = bounds["x"] + bounds["w"] / 2
    y = bounds["y"] + bounds["h"] / 2
    result = reply(session, f"{target}click {x:.1f} {y:.1f}")
    check(result == "pointer true" if target else result != "failed", f"click rejected at {x}, {y}")


def wait_frameless_rect(session):
    return wait(lambda: video_rect(session), lambda r: (
        r and r[0] == r[1] == 0 and abs(r[2] - r[3] * 16 / 9) <= 1
    ), "16:9 video filling the entire frameless window")


def check_frameless_during_load(session, movie):
    """Hold the first byte until both layout changes have been painted."""
    requested, release = Event(), Event()
    data = movie.read_bytes()

    class Movie(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if self.path != "/video.mp4":
                return self.send_error(404)
            requested.set()
            if not release.wait(20):
                return self.send_error(408)
            self.send_response(200)
            self.send_header("Content-Type", "video/mp4")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            # mpv can close a probe request before reading the entire clip.
            with suppress(BrokenPipeError, ConnectionResetError):
                self.wfile.write(data)

    show_test_window(session)
    if not session.query_ui_json()["directory_open"]:
        key(session, "tab")
    with ThreadingHTTPServer(("127.0.0.1", 0), Movie) as server:
        worker = Thread(target=server.serve_forever)
        worker.start()
        try:
            key(session, f"{MOD}-u")
            wait(lambda: interaction(session), lambda r: r["form_focus"], "URL input")
            for char in f"http://127.0.0.1:{server.server_port}/video.mp4":
                key(session, char)
            key(session, "enter")
            check(requested.wait(6), "no request for the test movie")
            # Network I/O can start before the dialog backdrop leaves the hit-test tree.
            # Size the test window after submission and use only a subsequent layout.
            wait(lambda: interaction(session), lambda r: not r["dialog_open"], "URL dialog closed")
            before = session.query_ui_json()["renders"]
            session.resize(1080, 480, settle_s=0)
            start = wait(session.query_ui_json, lambda u: (
                u["renders"] > before and u["directory_open"] and u["bounds"]["frame_toggle"]
                and abs(u["window"]["w"] - 1080) <= 2 and abs(u["window"]["h"] - 480) <= 2
            ), "painted frame toggle after URL submission")
            check(not start["shell"]["fit_window_to_video"], "expected continuous fit to be off")
            click(session, start["bounds"]["frame_toggle"])
            docked = wait(session.query_ui_json, lambda u: (
                u["renders"] > start["renders"] and u["window_frame"] == "frameless"
                and u["bounds"]["sidebar_toggle"]
            ), "frameless with docked sidebar")
            click(session, docked["bounds"]["sidebar_toggle"])
            wait(session.query_ui_json, lambda u: (
                u["renders"] > docked["renders"] and not u["directory_open"]
            ), "painted viewport with sidebar closed")
            check(not interaction(session)["media_ready"], "movie already loaded before first byte")
            release.set()
            wait(lambda: interaction(session), lambda r: r["media_ready"], "stream loaded")
            rect = wait_frameless_rect(session)
            session.move_mouse(380, 8)
            header = wait(session.query_ui_json, lambda u: u["bounds"]["frame_toggle"], "hover titlebar")
            check(not header["shell"]["fit_window_to_video"], "one-shot fit left the lock on")
            click(session, header["bounds"]["frame_toggle"])
            wait(session.query_ui_json, lambda u: u["window_frame"] == "standard", "return to standard")
            return rect
        finally:
            release.set()
            server.shutdown()
            worker.join()


def check_frameless(session):
    # Use rendered hit targets, including while the header overlays the video.
    def header(mode, visible=True):
        snap = wait(session.query_ui_json, lambda s: (
            s["shell"]["titlebar_mode"] == mode and s["shell"]["titlebar_visible"] == visible
            and bool(s["bounds"]["frame_toggle"]) == visible
        ), f"{mode} titlebar visible={visible}")
        errors = ui["validate_ui_snapshot"](snap, expected_titlebar_mode=mode,
                                             expect_titlebar_visible=visible)
        check(not errors, errors)
        return snap

    session.resize(1080, 480)
    if not session.query_ui_json()["directory_open"]:
        key(session, "tab")
    click(session, header("docked")["bounds"]["frame_toggle"])
    wait(session.query_ui_json, lambda s: s["window_frame"] == "frameless", "frameless mode")
    wait(lambda: video_rect(session), lambda r: r and r[0] > 0 and r[1] > 0 and abs(r[2] - r[3] * 16 / 9) <= 1,
         "docked sidebar and header excluded from video fit")
    click(session, header("docked")["bounds"]["sidebar_toggle"])
    session.move_mouse(380, 220)
    first = wait_frameless_rect(session)
    closed = header("overlay_hover", False)
    check(not closed["shell"]["fit_window_to_video"], "single fit enabled the continuous lock")
    check(first[2:] == [closed["window"][k] for k in ("w", "h")], closed["window"])

    session.move_mouse(380, 8)
    hover = header("overlay_hover")
    check(video_rect(session) == first, "revealing the header moved the video")
    click(session, hover["bounds"]["presets"])
    session.move_mouse(380, 220)
    wait(lambda: reply(session, "state"), lambda r: "popover=Some(Presets)" in r, "preset menu")
    header("overlay_hover")
    key(session, "escape")
    # Wait until the popover backdrop has left the rendered hit-test tree.
    header("overlay_hover", False)
    session.move_mouse(350, 8)
    click(session, header("overlay_hover")["bounds"]["settings"])
    settings_window(session)
    session.move_mouse(380, 220)
    close_settings(session)
    header("overlay_hover", False)
    session.move_mouse(380, 10)
    click(session, header("overlay_hover")["bounds"]["sidebar_toggle"])
    header("docked")
    session.move_mouse(380, 220)
    key(session, "tab")
    header("overlay_hover", False)
    check(wait_frameless_rect(session) == first, "repeated sidebar toggle changed the fitted window")

    # A manual resize must remain free. A floating drawer must consume no video space.
    small = session.resize(480, 320)
    check(abs(small["window"]["h"] - 320) <= 1, small["window"])
    for popup in ("true", "false"):
        before = session.query_ui_json()["renders"]
        key(session, "tab")
        wait(lambda: reply(session, "state"), lambda r: f"popup={popup}" in r, f"drawer open={popup}")
        # The popup backdrop intercepts pointer events until the next paint.
        wait(session.query_ui_json, lambda s: s["renders"] > before, f"painted drawer open={popup}")
    session.move_mouse(200, 8)
    compact = header("overlay_hover")
    check(compact["window"] == small["window"], compact["window"])
    click(session, compact["bounds"]["frame_toggle"])
    wait(session.query_ui_json, lambda s: s["window_frame"] == "standard", "return to standard")
    header("docked")
    session.resize(1200, 660)
    report = {"video_rect": first, "drawer_window": small["window"]}
    if sys.platform == "win32":
        # The standard frame becomes a client-side hover strip in fullscreen.
        # Win32 non-client caption areas no longer receive clicks in this mode.
        key(session, "f")
        wait(lambda: reply(session, "state"), lambda r: " fullscreen=true " in r, "fullscreen")
        full_rect = wait(lambda: video_rect(session), lambda r: r and r[0] == r[1] == 0,
                         "video filling the fullscreen viewport")
        # A state change can precede the native resize. Send the gesture only
        # once the fullscreen viewport has painted, in its new coordinates.
        session.move_mouse(380, 220)
        hidden = header("overlay_hover", False)
        check(not hidden["shell"]["viewport_drag_window"], "fullscreen can drag the window")
        session.move_mouse(380, 0)
        header("overlay_hover")
        check(video_rect(session) == full_rect, "fullscreen header moved the video")
        session.move_mouse(380, 220)
        header("overlay_hover", False)
        # Exit is the centre of the three 40px caption buttons at the right edge.
        exit_x = hidden["window"]["w"] - 60
        session.move_mouse(exit_x, 8)
        header("overlay_hover")
        reply(session, f"click {exit_x:.1f} 8")
        wait(lambda: reply(session, "state"), lambda r: " fullscreen=false " in r,
             "exit via the fullscreen caption button")
        wait(lambda: video_rect(session), lambda r: r and r[1] > 0,
             "restored video below the docked header")
        header("docked")
        report["fullscreen_hover_exit"] = True
    return report


def check_toolbar(session):
    build = runpy.run_path(str(SCRIPTS / "tests" / "toolbar_fixture.py"))["build_toolbar_fixture"]
    plugin = build(session.private_dir / "fixtures")
    session.install_dev_plugin(plugin, expected_plugin_id="test.toolbar")
    check(not session.query_ui_json()["plugins"]["toolbar_buttons"], "toolbar ran before first use")
    session.start_plugin("test.toolbar")
    results = []

    def visible_dock():
        snap = session.query_ui_json()
        if not snap["dock_visible"] or not snap["bounds"]["dock"]:
            return session.reveal_dock()
        return snap

    # Equal physical width, different effective layout width. The final case
    # exercises the same actions in a genuinely narrow window.
    for width, size, shortcut, expected in [
        (1440, "small", "-", 8), (1440, "standard", "0", 4),
        (1440, "large", "=", 4), (1440, "xlarge", "=", 2),
        (960, "standard", "0", 2),
    ]:
        before = session.query_ui_json()["renders"]
        key(session, f"{MOD}-{shortcut}")
        # The setting changes synchronously. Let resize wait for the resulting
        # paint before comparing the measured titlebar and toolbar to that size.
        session.resize(width, 700)
        session.reveal_dock()
        snap = wait(visible_dock, lambda s: (
            s["renders"] > before and s["ui_size"] == size
            and abs(s["window"]["w"] - width) <= 2
            # Layout probes are published on paint, one frame after the size setting.
            and len(s["plugins"]["toolbar_buttons"]) == s["plugins"]["toolbar_visible"]
            and s["plugins"]["toolbar_buttons"] and s["bounds"]["plugin_overflow"]
        ), f"measured toolbar at width {width} and size {size}")
        # Independently rounded logical bounds at fractional display scales.
        errors = ui["validate_ui_snapshot"](snap, expect_dock_visible=True, bounds_tolerance=0.5)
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

    # At 960px, button 3 starts the overflow. Buttons 6 and 7 have the
    # same label and action. The next Down must reach button 8.
    click(session, visible_dock()["bounds"]["plugin_overflow"])
    menu = wait(session.query_ui_json, lambda s: s["plugins"]["toolbar_overflow_buttons"],
                "keyboard overflow menu")
    items = menu["plugins"]["toolbar_overflow_buttons"]
    check([(b["id"], b["action_id"]) for b in items[3:6]] == [
        ("button-6", "pick-6"), ("button-7", "pick-6"), ("button-8", "pick-8"),
    ], items)
    key(session, "home")
    for _ in range(5):
        key(session, "down")
    key(session, "enter")
    selected = wait(visible_dock, lambda s: picked(s, 6) or picked(s, 8), "keyboard reply")
    check(picked(selected, 8), selected["plugins"]["toolbar_buttons"])
    results.append({"keyboard_after_duplicates": 8})

    # The status-only action moves from the dock to More. A toolbar +N
    # trigger remains mounted at this width and must not duplicate the action.
    wide = wait(visible_dock, lambda s: s["plugins"]["status_buttons"], "inline status")
    buttons = wide["plugins"]["status_buttons"]
    check(wide["plugins"]["status_visible"] == len(buttons) == 1, buttons)
    check(buttons[0]["action_id"] == "pick-11", buttons)
    click(session, buttons[0]["bounds"])
    inline = wait(visible_dock, lambda s: picked(s, 11), "inline status reply")
    click(session, inline["plugins"]["toolbar_buttons"][0]["bounds"])
    wait(visible_dock, lambda s: picked(s, 1), "reset fixture selection")
    session.resize(700, 480)
    narrow = wait(visible_dock, lambda s: (
        s["plugins"]["status_total"] == 1 and s["plugins"]["status_visible"] == 0
        and s["bounds"]["plugin_overflow"] and s["bounds"]["more_menu"]
    ), "narrow dock with hidden status group")
    check(not narrow["plugins"]["status_buttons"], narrow["plugins"])
    click(session, narrow["bounds"]["plugin_overflow"])
    overflow = wait(session.query_ui_json, lambda s: s["plugins"]["toolbar_overflow_buttons"],
                    "toolbar-only +N menu")
    check(not overflow["plugins"]["status_buttons"], overflow["plugins"])
    key(session, "escape")
    snap = wait(visible_dock, lambda s: not s["plugins"]["toolbar_overflow_buttons"],
                "closed +N menu")
    click(session, snap["bounds"]["more_menu"])
    more = wait(session.query_ui_json, lambda s: s["plugins"]["status_buttons"],
                "status action in More")
    items = more["plugins"]["status_buttons"]
    check(len(items) == 1 and items[0]["action_id"] == "pick-11", items)
    click(session, items[0]["bounds"])
    wait(visible_dock, lambda s: picked(s, 11), "More status reply")
    results.append({"status": "pick-11", "inline_width": 960, "more_width": 700})
    session.resize(960, 700)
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
            session.reveal_dock()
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
            click(session, button, target="settings-window ")
            wait(session.query_ui_line, lambda r: "settings.conf" in r, "failed retry warning")
            failed = interaction(session)
            check(failed["privacy"] and failed["save_pending"] and failed["retry_settings"], failed)
            profile.rmdir()
            if original.exists():
                original.replace(profile)
            click(session, failed["retry_settings"], target="settings-window ")
            wait(lambda: interaction(session),
                 lambda r: not r["save_pending"] and not r["retry_settings"], "successful retry")
            check("privacy_mode = true" in profile.read_text(encoding="utf-8"), "retry lost privacy")
            close_settings(session)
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
    try:
        text = subprocess.check_output(["vmmap", "-summary", str(pid)], text=True,
                                       stderr=subprocess.DEVNULL, timeout=15)
    except (OSError, subprocess.SubprocessError):
        return {"vmmap": "unavailable"}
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
            start = time.perf_counter_ns()
            for offset in range(72):
                state = hover(session, 16 + offset % count)
                ids.add(state["painted_preview"]["id"])
                check(len(state["hover_buckets"]) <= 64, "hover cache exceeded 64")
            if phase == "eviction":
                check(len(state["hover_buckets"]) == 64, "eviction path not exercised")
            samples.append({
                "elapsed_ms": elapsed_ms(start), "phase": phase, "pass": n + 1, "painted_ids_so_far": len(ids),
                "cached": len(state["hover_buckets"]), **memory_sample(session.proc.pid),
            })
    return samples


def sweep_covers(session, movie, passes):
    """Scroll a local directory using the actual keyboard and virtualized list."""
    wait(session.query_ui_line, lambda line: f" rows={COVERS + 1} " in line, "directory scan")
    samples = []
    ids = set()
    if not session.query_ui_json()["directory_open"]:
        key(session, "tab")
    reply(session, "sidebar browse")
    for n in range(passes + 1):
        start = time.perf_counter_ns()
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
            "elapsed_ms": elapsed_ms(start), "phase": "eviction" if n else "control", "pass": n,
            "painted_ids_so_far": len(ids), "cached": state["video_thumbnails"],
            **memory_sample(session.proc.pid),
        })
    # After timing, move the last focused file down one row. The viewport and
    # Enter must follow the same file, even when playback is still on row 1.
    last = movie.with_name(f"clip-{COVERS - 1:03}.mp4")
    os.link(movie, movie.with_name("added-before.mp4"))
    key(session, f"{MOD}-r")
    wait(session.query_ui_line, lambda line: f" rows={COVERS + 2} " in line, "directory refresh")
    wait(lambda: interaction(session), lambda r: COVERS + 1 in dict(r["directory_covers"]),
         "focused cover after refresh")
    key(session, "enter")
    wait(lambda: at_path(session, last), bool, "open the same file after refresh")
    return samples


# Optional measurements used by performance.py. Only these probes require the
# two-millisecond observer interval. Existing interaction checks keep their cadence.
def elapsed_ms(start):
    return (time.perf_counter_ns() - start) / 1_000_000


def perf_startup(session, mode, row):
    first = wait(session.query_ui_json, lambda s: s["renders"] > 0, "render", interval=0.002)
    row["values"][f"{mode}.first_ui_ms"] = elapsed_ms(session.launch_started_ns)
    row.update(renders=[first["renders"]], window=first["window"], sidebar=[first["directory_open"]])
    perf_tab(session, mode, row, first)
    # Make the next launch genuinely warm. Keep this outside every timed region.
    wait(session.query_ui_json, lambda s: {"iris.guides", "iris.webdav"} <= set(s["installed_plugins"]),
         "installed bundled plugins", timeout=20)


def perf_tab(session, mode, row, first):
    start = time.perf_counter_ns()
    key(session, "tab")
    changed = wait(session.query_ui_json, lambda s: (
        s["directory_open"] != first["directory_open"] and s["renders"] > first["renders"]
    ), "render after Tab", interval=0.002)
    finish = time.perf_counter_ns()
    row["values"][f"{mode}.first_interaction_ms"] = (finish - session.launch_started_ns) / 1_000_000
    row["values"][f"{mode}.tab_ms"] = (finish - start) / 1_000_000
    row["renders"].append(changed["renders"])
    row["sidebar"].append(changed["directory_open"])
    if changed["directory_open"]:
        key(session, "tab")
        wait(session.query_ui_json, lambda s: not s["directory_open"], "closed sidebar")


def number(session, prop):
    value = session.get_prop(prop)
    try:
        parsed = float(value)
        return parsed if math.isfinite(parsed) else None
    except (TypeError, ValueError):
        return None


def at_path(session, expected):
    current = session.get_prop("path")
    normalize = ui["normalized_media_path"]
    return current is not None and normalize(current) == normalize(expected)


def perf_video(session, movie, row):
    def ready(target):
        if not at_path(session, movie) or session.get_prop("vo-configured") != "yes":
            return False
        if session.get_prop("video-out-params/dw") != "640" or session.get_prop("seeking") != "no":
            return False
        position = number(session, "time-pos")
        return position is not None and target <= position < target + 2

    start = time.perf_counter_ns()
    session.send(f"open {movie}")
    wait(lambda: ready(0), bool, "configured video output", interval=0.002)
    row["values"]["video.open_to_vo_ms"] = elapsed_ms(start)
    row["output"] = {name: session.get_prop(name) for name in (
        "current-vo", "current-ao", "hwdec-current", "container-fps", "display-fps")}
    samples = []
    if row["output"]["current-ao"] not in (None, "null") and number(session, "audio-out-params/samplerate"):
        for _ in range(24):
            position = number(session, "time-pos")
            offset = number(session, "avsync")
            if position is not None and offset is not None and (not samples or position > samples[-1]["pos_s"]):
                samples.append({"pos_s": position, "offset_ms": offset * 1000, "elapsed_ms": elapsed_ms(start)})
            time.sleep(0.04)
    row["avsync"] = samples
    if len(samples) > 1:
        row["values"]["video.abs_avsync_ms"] = [abs(s["offset_ms"]) for s in samples]
    row["values"]["video.frame_drop_count"] = number(session, "frame-drop-count")
    start = time.perf_counter_ns()
    check(reply(session, "mpv seek 6 absolute+exact").endswith(" ok"), "seek failed")
    wait(lambda: ready(6), bool, "post-seek output position", interval=0.002)
    row["values"]["video.seek_to_vo_ms"] = elapsed_ms(start)


def perf_photos(session, photos, row):
    def ready(path, width):
        state = interaction(session)
        if not state.get("media_ready") or state.get("photo_upgrading"):
            return False
        if state.get("photo_native"):
            source = state.get("photo_source_size")
            return (isinstance(source, list) and len(source) == 2 and source[0] == width
                    and reply(session, f"photo-path-matches {path}") == "true")
        return at_path(session, path) and session.get_prop("video-params/w") == str(width)

    latencies = []
    for index, (path, width) in enumerate(photos):
        start = time.perf_counter_ns()
        if index == 0:
            session.send(f"open {path}")
        else:
            key(session, "right")
        wait(lambda: ready(path, width), bool, "next photo path and decoded dimensions", interval=0.002)
        latencies.append(elapsed_ms(start))
        if index == 0:
            wait(session.query_ui_line, lambda line: f" rows={len(photos) + 1} " in line, "photo scan")
    row["values"]["photo.open_ms"] = latencies[0]
    row["values"]["photo.flip_ms"] = latencies[1:]


def start_render_probe(session):
    check(reply(session, "perf-start") == "ok", "perf-start failed")


def perf_snapshot(session):
    def read():
        prefix = "[iris/control] perf "
        session.send("perf-json")
        return json.loads(session.wait_for(prefix)[1][len(prefix):])

    return wait(read, lambda r: len(r["render_intervals_us"]) >= 180,
                "180 GPUI intervals", timeout=12, interval=0.1)


def perf_cycles(session, movie, count, sample_rss, row):
    def windows():
        return json.loads(reply(session, "windows"))

    def snapshot():
        text = subprocess.check_output(["ps", "-M", "-p", str(session.proc.pid)], text=True, timeout=5)
        threads = len(text.strip().splitlines()) - 1  # macOS ps -M prints one header
        rss, _, cpu = sample_rss(session.proc)
        check(threads > 0 and rss, "missing process counters")
        return {"threads": threads, "rss_bytes": rss, "cpu_seconds_sampled": cpu}

    initial = windows()
    check(len(initial) == 1, "expected one primary window")
    primary = initial[0]["id"]
    row["baseline"] = snapshot()
    row["cycles"] = []
    for _ in range(count):
        start = time.perf_counter_ns()
        check(reply(session, f"new-window {movie}") == "ok", "new window failed")
        wait(windows, lambda ws: len(ws) == 2 and ws[0]["id"] != primary, "new window")
        wait(lambda: at_path(session, movie) and session.get_prop("video-params/w") == "640",
             bool, "video in new window")
        key(session, "cmd-w")
        wait(windows, lambda ws: len(ws) == 1 and ws[0]["id"] == primary, "primary survives")
        latency = elapsed_ms(start)
        row["cycles"].append({"elapsed_ms": latency, **snapshot()})
    for metric, field in (("cycle_ms", "elapsed_ms"), ("post_rss_bytes", "rss_bytes"), ("post_threads", "threads")):
        row["values"]["window." + metric] = [step[field] for step in row["cycles"]]


def plugin_counters(session):
    reason, safe, *values = reply(session, "plugin-lifecycle").split()
    fields = ("discovered", "compiles", "instances", "calls", "active", "standby")
    return dict(reason=reason, safe=safe, **dict(zip(fields, map(int, values), strict=True)))


def check_plugin_lifecycle(binary, package):
    """Install through native review, then exercise fresh processes on the same disposable profile."""
    report = {}
    profile = tempfile.TemporaryDirectory(prefix="iris-lifecycle-")

    def observe(session, label, *, safe=False, triggered=False):
        image = ui["write_synthetic_test_png"](session.private_dir / f"{label}.png")
        session.open_and_wait(image)
        check(interaction(session)["photo_native"], "expected a native photo")
        # Let the initial media fit finish before opening a menu. A window
        # resize dismisses overlays even when the pointer hit was correct.
        session.resize(960, 640)
        show_test_window(session)
        x, y, width, height = wait(lambda: video_rect(session), lambda r: r and min(r[2:]) > 0,
                                   "photo viewport")
        reply(session, f"right-click {x + width / 2:.1f} {y + height / 2:.1f}")
        wait(lambda: interaction(session), lambda r: r["context_menu_scene"], "photo menu")
        key(session, "escape")
        wait(lambda: interaction(session), lambda r: not r["context_menu_scene"], "dismiss photo menu")
        if triggered:
            wait(lambda: plugin_counters(session), lambda c: c["calls"] > 0, "matched automation")
        time.sleep(0.5)
        snapshot = plugin_counters(session)
        report[label] = snapshot
        check(snapshot["safe"] == str(safe).lower(), snapshot)
        check(snapshot["reason"] == ("Some(CliFlag)" if safe else "None"), snapshot)
        check(snapshot["compiles"] == snapshot["instances"] == int(triggered), snapshot)
        check(bool(snapshot["calls"]) == triggered, snapshot)
        if safe:
            check(snapshot["active"] == snapshot["standby"] == 0, snapshot)

    with profile as folder, zipfile.ZipFile(package) as source:
        manifest = json.loads(source.read("plugin.json"))
        check(manifest["id"] == "example.watch-stats", "expected the watch-stats example")
        manifest["auto_rules"] = [dict(id="speed", title="Speed", controls=["playback_speed"],
                                       default_enabled=True)]
        with IrisHarnessSession(binary, profile=profile) as session:
            observe(session, "empty")
            for index in range(50):
                manifest["id"] = f"sample.auto{index:02}"
                path = Path(folder) / (manifest["id"] + ".irisplugin")
                with zipfile.ZipFile(path, "w") as archive:
                    archive.writestr("plugin.json", json.dumps(manifest))
                    for member in source.namelist():
                        if member != "plugin.json":
                            archive.writestr(member, source.read(member))
                session.install_dev_plugin(path, settle_s=0)
        with IrisHarnessSession(binary, profile=profile) as session:
            wait(lambda: plugin_counters(session), lambda c: c["discovered"] == report["empty"]["discovered"] + 50,
                 "50 discovered plugins")
            observe(session, "unrelated")
            check(reply(session, "plugin-photo-trigger sample.auto02") == "true", "photo opt-in rejected")
            observe(session, "one_match", triggered=True)
        with IrisHarnessSession(binary, profile=profile, safe_mode=True) as session:
            observe(session, "safe", safe=True)
            check(reply(session, "safe-disable-plugin sample.auto02") == "true",
                  "safe recovery failed to disable the installed automation")
            primary = interaction(session)["window_id"]
            check(reply(session, "new-window") == "ok", "new window failed")
            wait(lambda: interaction(session), lambda r: r["window_id"] != primary, "safe second window")
            observe(session, "safe_second", safe=True)
        with IrisHarnessSession(binary, profile=profile) as session:
            observe(session, "reopened")
            check(report["reopened"]["discovered"] == report["unrelated"]["discovered"], report)
            check(reply(session, "plugin-photo-trigger sample.auto02") == "false",
                  "disabled plugin accepted a trigger on restart")
            check(reply(session, "plugin-photo-trigger sample.auto03") == "true",
                  "recovery disabled an unrelated plugin")
            report["disabled_after_restart"] = "sample.auto02"
    return report


def set_windows_slider(session, movie, seconds):
    """Keep a native UIA reference across a media change, then acquire the new slider."""
    script = r"""
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$element = [System.Windows.Automation.AutomationElement]
$scope = [System.Windows.Automation.TreeScope]
$property = 'System.Windows.Automation.PropertyCondition'
# Target the visible window. Searching the desktop can block on unrelated
# providers and can select a helper window owned by this same process.
$iris = [System.Diagnostics.Process]::GetProcessById([int]$env:IRIS_SLIDER_PID)
$handle = $iris.MainWindowHandle
if ($handle -eq [IntPtr]::Zero) { throw 'Missing main player window' }
Write-Output 'UIA connecting to the player window'
$window = $element::FromHandle($handle)
if ($window.Current.ProcessId -ne $iris.Id) { throw 'Wrong UIA window owner' }
$slider = New-Object $property($element::ControlTypeProperty, [System.Windows.Automation.ControlType]::Slider)
Write-Output 'UIA locating the slider'
$target = [double]$env:IRIS_SLIDER_TARGET
# AccessKit creates the tree on the first native query.
for ($i = 0; $i -lt 40; $i++) {
    $control = $window.FindFirst($scope::Descendants, $slider)
    if ($control) { break }
    Start-Sleep -Milliseconds 100
}
if (!$control -or !$control.Current.Name) { throw 'Missing labelled slider' }
$range = $control.GetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern)
if ($range.Current.IsReadOnly -or $range.Current.Minimum -ne 0 -or $range.Current.Maximum -lt $target) {
    throw 'Incorrect slider bounds or permission'
}
Write-Output 'UIA slider ready'
[IO.File]::WriteAllText($env:IRIS_SLIDER_READY, 'ready')
if ([Console]::ReadLine() -ne 'changed') { throw 'Media change failed' }
try {
    $range.SetValue($target)
    throw 'Old slider still accepted SetValue'
} catch [System.Windows.Automation.ElementNotAvailableException] {}
$control = $window.FindFirst($scope::Descendants, $slider)
if (!$control -or !$control.Current.Name) { throw 'Missing replacement slider' }
$range = $control.GetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern)
$control.SetFocus()
$range.SetValue($target)
for ($i = 0; $i -lt 40; $i++) {
    if ($control.Current.HasKeyboardFocus -and [Math]::Abs($range.Current.Value - $target) -lt 0.4) { exit 0 }
    Start-Sleep -Milliseconds 100
}
throw 'Slider focus or value was not updated'
"""
    # Opening a console would steal focus and cancel the next GPUI drag.
    ready = session.private_dir / "slider.ready"
    other = movie.with_name("other.mp4")
    shutil.copyfile(movie, other)
    env = dict(os.environ, IRIS_SLIDER_PID=str(session.proc.pid), IRIS_SLIDER_TARGET=str(seconds),
               IRIS_SLIDER_READY=str(ready))
    with subprocess.Popen(["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
                          creationflags=subprocess.CREATE_NO_WINDOW, stdin=subprocess.PIPE,
                          env=env) as provider:
        try:
            # Distinguish a failed native assertion from a slow PowerShell startup.
            wait(lambda: ready.exists() or provider.poll() is not None, bool,
                 "UI Automation helper startup", timeout=30)
            check(ready.exists() and provider.poll() is None,
                  f"UI Automation helper exited before slider readiness (exit={provider.returncode})")
            session.open_and_wait(other)
            check(session.pause_playback(), "pause replacement media")
            wait(lambda: session.get_prop("pause"), lambda p: p == "yes", "replacement pause")
            provider.communicate(input=b"changed\r\n", timeout=12)
            check(provider.returncode == 0, "UI Automation slider replacement failed")
        finally:
            if provider.poll() is None:
                provider.kill()


def check_workbench_video(session, package, movie):
    """Use the unmodified cinema home and a fresh local open, without a network account."""
    plugin = "example.deep-cinema"
    session.install_dev_plugin(package.resolve(), expected_plugin_id=plugin)
    show_test_window(session)
    reply(session, f"workbench open {plugin}")
    wait(lambda: reply(session, "workbench"), lambda v: v == "- true 1", "cinema consent")
    key(session, "enter")
    wait(lambda: reply(session, "workbench"), lambda v: v == f"{plugin} false 1", "cinema home")
    session.resize(1140, 700)
    wait(lambda: video_rect(session), lambda rect: not rect, "home without viewport")
    local = session.private_dir / "cinema-local.mp4"
    shutil.copyfile(movie, local)
    session.open_and_wait(local)
    rect = wait(lambda: video_rect(session), bool, "local file opens on the player page")
    check(session.pause_playback(), "pause local playback")
    wait(lambda: session.get_prop("pause"), lambda value: value == "yes", "paused local clip")
    wait(lambda: interaction(session), lambda state: state["viewport_focus"], "local open keyboard focus")
    # The host history controls sit above the viewport in a 34-point bar.
    bar_y = rect[1] - 17
    reply(session, f"click 28 {bar_y}")
    wait(lambda: video_rect(session), lambda r: not r, "back to cinema home")
    reply(session, f"click 76 {bar_y}")
    wait(lambda: video_rect(session), bool, "forward to player")
    check(session.media_is_ready(local) and session.get_prop("pause") == "yes",
          "page history restarted or replaced the movie")
    wait(lambda: interaction(session), lambda state: state["viewport_focus"], "player keyboard focus")
    for expected in ("no", "yes"):
        key(session, "space")
        wait(lambda: session.get_prop("pause"), lambda value: value == expected, "player shortcut")

    frame = session.private_dir / "cinema.png"
    heights = []
    for width, height in ((1140, 700), (564, 700), (450, 330), (1140, 700)):
        size = session.resize(width, height)["window"]
        x, y, w, h = wait(lambda: video_rect(session), lambda rect: (
            rect and abs(rect[2] - size["w"]) < 2 and rect[3] > 0
        ), "resized cinema viewport")
        heights.append(h)

        def red_frame():
            if not session.snap(frame):
                return False
            image = ui["load_image_rgb"](frame)
            col = int((x + w / 2) * image.width / size["w"])
            row = int((y + h / 2) * image.height / size["h"])
            offset = 3 * (row * image.width + col)
            red, green, blue = image.rgb[offset:offset + 3]
            return red > 160 and green < 80 and blue < 80

        wait(red_frame, bool, "native red frame through the workbench background", interval=0.1)
    check(min(heights[0], heights[-1]) > 700 * 0.7, "control row took over the video area")
    check(0 < heights[2] < heights[1] < heights[0], "narrow layout lost its viewport")
    reply(session, "workbench exit")
    check(session.get_prop("pause") == "yes", "workbench changed playback")
    return {"local_open": True, "history_preserved": True, "red_frames": len(heights),
            "viewport_heights": heights}


def concentric_dial_fixture(session, package):
    """Keep the original arc last so the probe reports its full radius."""
    fixture = session.private_dir / "example.concentric.irisplugin"
    with zipfile.ZipFile(package) as source, zipfile.ZipFile(fixture, "w") as out:
        manifest = json.loads(source.read("plugin.json"))
        check(not manifest["permissions"] and not manifest["entry"], "expected declarative dial")
        manifest["id"] = fixture.stem
        for entry in source.namelist():
            data = source.read(entry)
            if entry == "plugin.json":
                data = json.dumps(manifest).encode()
            elif entry == manifest["workbench"]["view"]:
                view = json.loads(data)
                canvas = next(n for n in view["children"] if n["kind"] == "canvas")
                outer = next(n for n in canvas["children"] if n.get("id") == "position")
                shape = outer["shape"]
                inner = {**outer, "id": "inner", "shape": {**shape, "radius": shape["radius"] / 2}}
                canvas["children"] = [inner, outer]
                data = json.dumps(view).encode()
            out.writestr(entry, data)
    return fixture


def dial_volume(session):
    # The mpv property uses a cubic gain curve. Assert the player's displayed percentage.
    return float(re.search(r"\bvol=(\S+)", reply(session, "state"))[1])


def workbench_document(session):
    # Rows are collected during prepaint. AppKit can occlude the test window
    # after a media fit or installation, leaving rows from the previous page.
    if sys.platform == "darwin" and reply(session, "window-visibility") == "occluded":
        focus_test_window(session)
    return json.loads(reply(session, "workbench-subtitle"))


def check_dial_transport(session, movie):
    """Use the main workbench's painted buttons and slider against a real player."""
    def button(action):
        def read():
            rows = workbench_document(session)["buttons"]
            return next((b["bounds"] for b in rows if b["action"] == action
                         and not b["in_slot"] and not b["disabled"] and b["bounds"]), None)
        return wait(read, bool, f"active {action} button")

    # Three siblings distinguish forward and backward even when navigation wraps.
    clips = session.private_dir / "dial-media"
    clips.mkdir()
    for name in ("a.mp4", "b.mp4", "c.mp4"):
        shutil.copyfile(movie, clips / name)
    session.open_and_wait(clips / "b.mp4")
    wait(session.query_ui_line, lambda line: " rows=4 " in line, "three clips and parent directory")
    for action, name in (("open_next", "c.mp4"), ("open_previous", "b.mp4")):
        click(session, button(action))
        wait(lambda: session.media_is_ready(clips / name), bool, f"{action} to {name}")
    check(session.pause_playback(), "pause after previous")
    wait(lambda: session.get_prop("pause"), lambda p: p == "yes", "paused on b.mp4")

    for mode in ("next", "repeat_all", "loop", "shuffle", "pause"):
        click(session, button("cycle_playback_mode"))
        wait(lambda: reply(session, "state"), lambda s: f" on_eof={mode} " in s, f"mode {mode}")

    def drag(command, ratio):
        bar, = wait(lambda: workbench_document(session)["volume_bars"],
                    lambda bars: len(bars) == 1 and bars[0] and bars[0]["w"] > 0, "volume bar")
        x, y = bar["x"] + bar["w"] * ratio, bar["y"] + bar["h"] / 2
        check(reply(session, f"{command} {x:.3f} {y:.3f}") != "failed", command)

    before = number(session, "time-pos")
    volume = dial_volume(session)
    for command, ratio in (("drag-start", 0.25), ("drag-move", 0.75)):
        drag(command, ratio)
        check(abs(dial_volume(session) - volume) < 0.1, "volume preview changed the player")
    drag("drag-end", 0.5)
    landed = wait(lambda: dial_volume(session), lambda v: abs(v - 50) <= 1, "volume release at 50%")
    key(session, "left")
    stepped = wait(lambda: dial_volume(session), lambda v: abs(v - (landed - 5)) < 0.1, "one volume step")
    for expected in ("yes", "no"):
        click(session, button("toggle_mute"))
        wait(lambda: session.get_prop("mute"), lambda v: v == expected, f"mute {expected}")
    check(abs(number(session, "time-pos") - before) < 0.3, "volume controls changed position")

    # These default shortcuts reach the same step() as Next/Previous media keys.
    # The harness exercises GPUI dispatch here. The OS media bridge needs separate testing.
    shortcuts = []
    for stroke, name in (("pagedown", "c.mp4"), ("pageup", "b.mp4")):
        rendered = session.query_ui_json()["renders"]
        key(session, stroke)
        wait(lambda: session.media_is_ready(clips / name), bool, f"{stroke} to {name}")
        check(session.pause_playback(), f"pause {name}")
        wait(lambda: session.get_prop("pause"), lambda p: p == "yes", f"paused on {name}")
        # A decoder can be ready while the canvas still holds handlers for
        # the previous media generation. Wait for the host and its controls.
        wait(lambda: reply(session, "state"), lambda s: f" dur={DURATION:.2f} paused=true " in s,
             f"paused host timeline for {name}")
        wait(session.query_ui_json, lambda s: s["renders"] > rendered, f"repaint after {stroke}")
        button("toggle_mute")
        position = number(session, "time-pos")
        current = dial_volume(session)
        check(abs(current - stepped) < 0.1, f"{stroke} changed volume to {current}")
        check(" on_eof=pause " in reply(session, "state"), f"{stroke} changed playback mode")
        check(position is not None and 0 <= position < 2, f"unexpected start of {name}: {position}")
        shortcuts.append(dict(key=stroke, clip=name, time_pos=position, volume=current))
    return stepped, shortcuts


def check_workbench_dial(session, package, movie):
    """Exercise the installed declarative arc through GPUI, with a paused real mpv session."""
    plugin = ui["read_plugin_manifest"](package)["id"]
    check(plugin in ("example.amber-dial", "example.amber-dial-marks"), "expected Amber Dial")
    session.install_dev_plugin(package.resolve(), expected_plugin_id=plugin)
    primary = interaction(session)["window_id"]
    normal = session.resize(960, 640)["window"]

    def dial():
        return tuple(map(float, reply(session, "workbench-dial").split()))

    def position():
        return float(session.get_prop("time-pos"))

    def normal_size(w):
        return all(abs(w[k] - normal[k]) <= 2 for k in ("w", "h"))

    def mouse(command, ratio, radius=1):
        angle = math.radians(start + sweep * ratio)
        x, y = cx + radius * r * math.cos(angle), cy + radius * r * math.sin(angle)
        check(reply(session, f"{command} {x:.3f} {y:.3f}") != "failed", f"{command} failed")

    def open_dial(plugin_id):
        reply(session, f"workbench open {plugin_id}")
        wait(lambda: reply(session, "workbench"), lambda s: s == "- true 1", "workbench consent")
        key(session, "enter")
        # Applying the workbench window size is asynchronous. Wait for the new
        # geometry before interpreting pointer coordinates from the render probe.
        size = wait(lambda: session.query_ui_json()["window"],
                    lambda w: abs(w["w"] - 680) <= 2 and abs(w["h"] - 360) <= 2,
                    "workbench size")
        # The first paint can still be centered in the previous window.
        return wait(dial, lambda d: d[4] > 0 and abs(d[3] - size["h"] / 2) <= 2,
                    "dial centered in resized window")

    seeks, _, cx, cy, r, start, sweep = open_dial(plugin)
    if plugin == "example.amber-dial-marks":
        wait(lambda: plugin_counters(session),
             lambda c: c["instances"] == 1 and c["calls"] > 0, "chapter marks guest", timeout=60, interval=0.1)
    # A normal secondary window must not inherit the temporary workbench size.
    check(reply(session, "new-window") == "ok", "new window failed")
    wait(lambda: interaction(session), lambda r: r["window_id"] != primary, "second primary")
    wait(lambda: session.query_ui_json()["window"], normal_size, "independent secondary size")
    check(reply(session, "workbench") == "- false 2", "workbench leaked to new window")
    # Windows closes through the system menu. Ctrl+W is not an Iris binding.
    check(reply(session, "close-window") == "ok", "close secondary window")
    wait(lambda: json.loads(reply(session, "windows")),
         lambda ws: len(ws) == 1 and ws[0]["id"] == primary, "primary survives")
    # MRU order changes on close before AppKit activates the surviving window.
    show_test_window(session)
    if plugin == "example.amber-dial":
        volume, shortcuts = check_dial_transport(session, movie)
        check(dial()[:2] == (seeks, -1), "transport controls dispatched a seek")
    _, _, cx, cy, r, start, sweep = dial()
    before = position()
    # Use the same ordered input path for both gestures. A Win32 click only
    # acknowledges posting, so its move/up could arrive during the next drag.
    mouse("drag-start", 0.5, 0.60)
    check(dial()[:2] == (seeks, -1), "miss outside ring started a seek")
    mouse("drag-end", 0.5, 0.60)
    check(dial()[:2] == (seeks, -1), "miss outside ring committed a seek")
    rendered = session.query_ui_json()["renders"]
    mouse("drag-start", 0.20)
    wait(dial, lambda d: abs(d[1] - 0.20) < 0.01, "arc press")
    mouse("drag-move", 0.50)
    wait(dial, lambda d: abs(d[1] - 0.50) < 0.01, "arc preview")
    check(dial()[0] == seeks and abs(position() - before) < 0.3, "preview changed playback")
    # A release can differ from the last pointer move. The release position wins.
    mouse("drag-end", 0.75)
    wait(dial, lambda d: d[:2] == (seeks + 1, -1), "one commit")
    landed = wait(position, lambda p: abs(p - DURATION * 0.75) < 0.4, "actual mpv landing")
    # A focused slider must consume the arrow exactly once. Moving focus
    # away and back must not turn this into a global playback shortcut.
    wait(session.query_ui_json, lambda s: s["renders"] > rendered, "dial focus in keyboard dispatch tree")
    key(session, "right")
    wait(position, lambda p: abs(p - (landed + 5)) < 0.4, "one keyboard step")
    dispatched = dial()[0] - seeks
    check(dispatched == 2, f"right arrow expected 2 cumulative seeks, got {dispatched}")
    key(session, "tab")
    key(session, "shift-tab")
    key(session, "left")
    wait(position, lambda p: abs(p - landed) < 0.4, "slider focus restored")
    dispatched = dial()[0] - seeks
    check(dispatched == 3, f"left arrow expected 3 cumulative seeks, got {dispatched}")
    for expected in ("no", "yes"):
        key(session, "space")
        wait(lambda: session.get_prop("pause"), lambda value: value == expected, "focused dial shortcut")
    target = position()
    dispatched = seeks + 3
    if sys.platform == "win32":
        target = 12.5
        set_windows_slider(session, movie, target)
        wait(position, lambda p: abs(p - target) < 0.4, "UI Automation seek")
        dispatched += 1
        check(dial()[0] == dispatched, "SetValue did not dispatch exactly once")
    # A pinned window can still be inactive. On macOS the chrome timer
    # clears hover on deactivation, even when the window stays visible.
    def hover_header():
        session.focus_main_window()
        session.move_mouse(308, 8)
        session.move_mouse(320, 8)

    def header_frame():
        frame = session.query_ui_json()
        if (sys.platform == "darwin" and not frame["shell"]["titlebar_visible"]
                and " tb_hover=false " in session.query_ui_line()):
            hover_header()
        return frame

    rendered = session.query_ui_json()["renders"]
    hover_header()
    wait(header_frame, lambda s: s["renders"] > rendered
         and s["shell"]["titlebar_visible"] and s["bounds"]["presets"],
         "exit controls reachable without a video viewport", interval=0.1)
    session.move_mouse(320, 200)
    # The visibility flag changes before prepaint removes the overlay's hit targets.
    wait(session.query_ui_json, lambda s: not s["shell"]["titlebar_visible"]
         and not s["bounds"]["presets"], "header unmounted before the next drag")
    for cancel in ("escape", "resize", "exit"):
        _, _, cx, cy, r, start, sweep = dial()
        mouse("drag-start", 0.5)
        wait(dial, lambda d: d[1] >= 0, f"press before {cancel}")
        mouse("drag-move", 0.25)
        wait(dial, lambda d: abs(d[1] - 0.25) < 0.01, "second preview")
        if cancel == "escape":
            key(session, "escape")
        elif cancel == "resize":
            session.resize(800, 500)
        else:
            reply(session, "workbench exit")
        wait(dial, lambda d: d[1] < 0, cancel)
        mouse("drag-end", 0.4)
        check(dial()[:2] == (dispatched, -1), f"late release after {cancel} committed")
        check(abs(position() - target) < 0.4 and session.get_prop("pause") == "yes",
              f"playback changed after {cancel}")
    wait(lambda: session.query_ui_json()["window"], normal_size, "restored normal size")
    report = {"normal_window": normal, "pointer_seeks": 1, "keyboard_steps": 2,
              "focused_space": True, "hover_header": True,
              "dispatches": int(dial()[0] - seeks), "time_pos": landed, "duration": DURATION,
              "uia_set_value": target if sys.platform == "win32" else None,
              "cancelled": ["escape", "resize", "exit"]}
    if plugin == "example.amber-dial":
        report["shortcut_navigation"] = shortcuts
        report["volume_after_exit"] = dial_volume(session)
        check(abs(report["volume_after_exit"] - volume) < 0.1, "seeking or leaving workbench changed volume")
        check(" on_eof=pause " in reply(session, "state"), "leaving workbench changed playback mode")
        fixture = concentric_dial_fixture(session, package)
        session.install_dev_plugin(fixture, expected_plugin_id=fixture.stem)
        count, _, cx, cy, r, start, sweep = open_dial(fixture.stem)
        report["concentric_landings"] = {}
        for ring, radius, end in (("inner", 0.5, 0.8), ("outer", 1, 0.4)):
            before = position()
            mouse("drag-start", 0.2, radius)
            wait(dial, lambda d: abs(d[1] - 0.2) < 0.01, f"{ring} press")
            mouse("drag-move", 0.6, radius)
            wait(dial, lambda d: abs(d[1] - 0.6) < 0.01, f"{ring} preview")
            check(dial()[0] == count and abs(position() - before) < 0.3, "premature seek")
            mouse("drag-end", end, radius)
            count += 1
            wait(dial, lambda d: d[:2] == (count, -1), f"{ring} single commit")
            report["concentric_landings"][ring] = wait(
                position, lambda p: abs(p - DURATION * end) < 0.4, f"{ring} landing")
        reply(session, "workbench exit")
        wait(lambda: session.query_ui_json()["window"], normal_size, "restored after two rings")
    return report


def check_portrait_window(session, movie):
    """Drive native presentation and temporary panel geometry with real media."""
    def size():
        return ui["normalize_window_size"](session.query_ui_json()["window"])

    def full_picture():
        return wait(lambda: video_rect(session),
                    lambda r: r and all(abs(a - b) <= 1 for a, b in zip(r, (0, 0, *size()))),
                    "edge-to-edge portrait video viewport")

    def enter():
        key(session, f"{MOD}-p")
        for letter in "shuping":
            key(session, letter)
        key(session, "enter")
        return wait(size, lambda s: s == (360, 640), "portrait window")

    focus_test_window(session)
    session.resize(900, 600)
    original = size()
    generation = interaction(session)["committed_generation"]
    position = session.get_prop("time-pos")
    entered = enter()
    full_picture()
    check(interaction(session)["committed_generation"] == generation, "switch reloaded the clip")
    check(session.get_prop("pause") == "yes" and session.get_prop("time-pos") == position,
          "switch changed the paused position")

    vertical = movie.with_name("vertical.mp4")
    make_movie(vertical, "testsrc2=", size="144x256")
    session.open_and_wait(vertical)
    session.pause_playback()
    check(size() == entered, "media aspect changed the window")
    full_picture()
    # A portrait local clip has no source command binding. A precise gesture
    # must not turn into a playlist step or leave a translated video surface.
    local_generation = interaction(session)["committed_generation"]
    for phase, dy in [("start", 0), ("move", -128), ("end", 0)]:
        session.scroll_pixels(phase, 140, 330, 0, dy)
    check(interaction(session)["committed_generation"] == local_generation,
          "unbound swipe changed the local clip")
    check(float(session.get_prop("video-pan-y")) == 0, "unbound swipe moved local video")
    dock = session.reveal_dock()["bounds"]
    # The first transport button mirrors More across the dock center.
    more = dock["more_menu"]
    left = 2 * dock["dock"]["x"] + dock["dock"]["w"] - more["x"] - more["w"]
    click(session, {**more, "x": left})
    drawer = wait(lambda: video_rect(session), lambda r: r and 0 < r[3] < entered[1] * 0.5,
                  "picture above the episode drawer")
    check(size() == entered, "drawer resized the window")
    key(session, "escape")
    full_picture()
    check(size() == entered, "first Escape closed portrait mode")
    for width, height in [(320, 569), (405, 720)]:
        session.resize(width, height)
        check(size() == (width, height), "narrow resize was rejected")
        bounds = session.reveal_dock()["bounds"]["more_menu"]
        check(bounds and bounds["x"] + bounds["w"] <= width, "More clipped in narrow mode")
    session.open_and_wait(movie)
    session.pause_playback()
    full_picture()
    check(size() == (405, 720), "landscape playback changed the portrait window")
    key(session, "escape")
    restored = wait(size, lambda s: s == original, "restored normal window")
    enter()
    close_last_window(session, "quit in portrait mode")
    return {"entered": entered, "drawer_video": drawer, "restored": restored,
            "unchanged_generation": generation}


def make_movie(movie, source, *, chapters=0, size="256x144"):
    metadata = None
    if chapters:
        metadata = ";FFMETADATA1\n" + "".join(
            f"[CHAPTER]\nTIMEBASE=1/1000\nSTART={i*500}\nEND={(i+1)*500}\ntitle=chaptest {i}\n"
            for i in range(chapters))
    subprocess.run([
        "ffmpeg", "-v", "error", "-nostdin", "-f", "lavfi", "-i",
        f"{source}duration={DURATION}:size={size}:rate=4",
        *(["-f", "ffmetadata", "-i", "pipe:0", "-map_chapters", "1"] if chapters else []),
        "-an", "-c:v", "libx264",
        "-g", "4", "-crf", "28", "-preset", "veryfast", "-pix_fmt", "yuv420p",
        "-movflags", "+faststart", str(movie),
    ], input=metadata, text=True, check=True)


def check_timed_commands(session, chapters):
    """Resolve real keyboard targets, including two different markers at the same time."""
    wait(lambda: number(session, "chapter-list/count"), lambda n: n == chapters, "fixture chapters")
    if session.query_ui_json()["directory_open"]:
        key(session, "tab")
    session.reveal_dock()
    click(session, wait(lambda: session.query_ui_json()["bounds"]["more_menu"], bool, "More"))
    last = (chapters - 1) / 2
    for strokes, seconds in [
        (["end"], last),
        ([f"{MOD}-p", *"marktest", "down", "down"], 63),
        ([f"{MOD}-p", *"chaptest", "up"], last),
    ]:
        for stroke in [*strokes, "enter"]:
            key(session, stroke)
        wait(lambda: number(session, "time-pos"), lambda t: t is not None and abs(t - seconds) < .26,
             f"{strokes} to {seconds}s")
        check(session.get_prop("pause") == "yes", "selecting a timestamp resumed playback")
    return {"last_chapter": chapters, "last_start": last, "after_equal_markers": 63}


def check_shortcut_actions(binary, log):
    """Exercise a remapped tap/hold and an overlapping recording on the actual settings surface."""
    profile = tempfile.TemporaryDirectory(prefix="iris-actions-")
    with profile as folder:
        root = Path(folder)
        (root / "settings.conf").write_text(
            "auto_update=off\nmuted=true\naudio_device=null\nhold_right_speed_boost=true\n"
            "hold_speed_boost_rate=3x\nseek_step=5\n", encoding="utf-8")
        path = root / "keymap.json"
        overrides = {"seek_forward": "d", "hold_speed_boost": "shift-d"}
        path.write_text(json.dumps({"scheme": "iris_default", "overrides": overrides}), encoding="utf-8")
        movie = root / "test.mp4"
        chapters = 160
        make_movie(movie, "testsrc2=", chapters=chapters)
        markers = {str(i): {"id": str(i), "position_ms": str(ms), "label": f"marktest {i}", "color": None}
                   for i, ms in enumerate((33000, 33000, 63000))}
        (root / "annotations.json").write_text(json.dumps({
            movie.resolve().as_uri(): {"rating": 0, "color": None, "markers": markers}
        }), encoding="utf-8")
        with IrisHarnessSession(binary, profile=profile, log_path=log) as session:
            def release(stroke):
                check(reply(session, "key-up " + stroke) == "ok", "key release failed")

            def speed(rate):
                wait(lambda: number(session, "speed"), lambda r: r == rate, f"{rate}x playback")

            focus_test_window(session)
            session.open_and_wait(movie)
            a = interaction(session)["window_id"]
            wait(lambda: session.get_prop("pause"), lambda v: v == "no", "playing")
            speed(1)
            start = number(session, "time-pos")
            key(session, "d")
            release("d")
            after = wait(lambda: number(session, "time-pos"), lambda t: t - start >= 4.5, "short tap")
            check(after - start < 7, "short tap dispatched more than one seek")
            key(session, "d")
            speed(3)
            check(reply(session, "key-repeat d") == "true", "missing held key")
            release("k")
            speed(3)
            b = new_player(session)
            focus_window(session, a)
            speed(1)
            release("d")
            key(session, "shift-d")
            speed(3)
            release("d")
            speed(1)
            check(session.pause_playback(), "could not pause after releasing the boost")
            wait(lambda: session.get_prop("pause"), lambda v: v == "yes", "paused after boost")
            close_player(session, b)
            focus_window(session, a)
            timed = check_timed_commands(session, chapters)

            def settings_key(stroke):
                check(reply(session, "settings-window key " + stroke) == "key true", stroke)

            def controls():
                return interaction(session)["settings_controls"]

            original = path.read_bytes()
            count = interaction(session)["pause_dispatches"]
            open_settings_tab(session, 5)
            click_setting(session, 3)
            for ch in "open settings":
                settings_key("space" if ch == " " else ch)
            for accept in (False, True):
                click_setting(session, 0)
                wait(controls, lambda c: c[2] and not c[1], "listening for shortcut")
                settings_key("space")
                wait(controls, lambda c: c[2] and c[1], "confirm or cancel conflict")
                check(reply(session, "shortcut-guard") == "2", "expected play/pause and photo advance")
                check(path.read_bytes() == original, "recording changed bindings before confirmation")
                click_setting(session, 1 if accept else 2)
                wait(controls, lambda c: not c[2], "recorder closed")
                if not accept:
                    check(path.read_bytes() == original, "cancelled recording changed keymap")
            check(json.loads(path.read_text(encoding="utf-8"))["overrides"] ==
                  {**overrides, "open_settings": "space"}, "unexpected shortcut edits")
            click_setting(session, 3)
            window_id = settings_window(session)
            settings_key("escape")
            check(settings_window(session) == window_id, "search escape closed settings")

            click_setting(session, 4)
            settings_key("a")
            for stroke, scrolled in (("up", True), ("down", False), ("up", True), ("u", False)):
                settings_key(stroke)
                wait(lambda: interaction(session)["settings_scroll_y"],
                     lambda y: (y < 0) == scrolled, f"settings search scroll after {stroke}")
            settings_key("escape")
            wait(controls, lambda c: c[3], "return to shortcut settings")
            close_settings(session)
            key(session, "space")
            settings_window(session)
            check(interaction(session)["pause_dispatches"] == count, "recording dispatched pause")
            close_settings(session)
            close_last_window(session, "shortcut actions")
        return {"tap": True, "boost": 3, "after_blur": 1, "affected": 2, "timed": timed,
                "cancelled_unchanged": True, "space_opens_settings": True, "settings_scroll": True}


def check_photo_shortcuts(binary, log):
    """Protect the visible original on decode failure, and keep Space bound to one photo action."""
    profile = tempfile.TemporaryDirectory(prefix="iris-photo-keys-")
    with profile as folder:
        root = Path(folder)
        (root / "settings.conf").write_text("auto_update=off\nmuted=true\naudio_device=null\n",
                                            encoding="utf-8")
        png = ui["write_synthetic_test_png"]
        a = png(root / "failed" / "a.png", 680, 450)
        b = a.with_name("b.png")
        b.write_bytes(b"invalid picture")
        c = png(a.with_name("c.png"), 680, 450)
        originals = {item: item.read_bytes() for item in (a, b, c)}
        still = png(root / "animation" / "a.png", 640, 448)
        motion = still.with_name("b.gif")
        motion.write_bytes(runpy.run_path(str(SCRIPTS / "photo_animation.py"))["fixtures"]()["motion.gif"])

        with IrisHarnessSession(binary, profile=profile, log_path=log) as session:
            def picture(path):
                wait(lambda: session.media_is_ready(path), bool, f"show {path.name}")
                return wait(lambda: interaction(session), lambda r: r["media_ready"] and r["viewport_focus"],
                            "picture focused")

            def gallery():
                return json.loads(reply(session, "gallery"))

            focus_test_window(session)
            session.open_and_wait(a)
            picture(a)
            key(session, "=")
            before = wait(lambda: interaction(session), lambda r: r["photo_view"][0] != 0, "zoom in")
            key(session, "z")
            wait(lambda: interaction(session), lambda r: r["photo_peek"], "temporary view")
            check(reply(session, "key-up z") == "ok", "release temporary view")
            wait(lambda: interaction(session), lambda r: not r["photo_peek"]
                 and r["photo_view"] == before["photo_view"], "restore zoom")
            key(session, "right")
            wait(lambda: interaction(session), lambda r: r["photo_open_failed"]
                 and r["photo_target_index"] == 1 and r["photo_stage"] == "failed", "bad image")
            for stroke in ("5", "shift-x", "s", "r", "delete"):
                session.send_key(stroke)
            blocked = interaction(session)
            check(blocked["photo_open_failed"] and not blocked["dialog_open"], "acted on a failed photo")
            check(" favorite=false " in reply(session, "state"), "favorited the retained photo")
            key(session, "right")
            picture(c)
            session.open_and_wait(still)
            picture(still)
            key(session, "shift-g")
            wait(gallery, lambda g: g["open"] and g["cursor"] == 0, "gallery opened")
            session.send_key("shift-g")
            check(gallery()["open"], "gallery shortcut escaped the grid")
            key(session, "right")
            wait(gallery, lambda g: g["cursor"] == 1, "move gallery cursor")
            key(session, "enter")
            picture(motion)
            key(session, "escape")
            wait(gallery, lambda g: g["open"] and g["cursor"] == 1, "return to gallery")
            key(session, "escape")
            wait(gallery, lambda g: not g["open"], "leave gallery")
            picture(motion)
            key(session, "p")
            wait(lambda: interaction(session), lambda r: r["slideshow"] and r["photo_animated"],
                 "animation in slideshow")
            key(session, "space")
            wait(lambda: interaction(session), lambda r: not r["slideshow"], "stop slideshow")
            check(reply(session, "key-repeat space") == "true", "held Space missing")
            check(reply(session, "key-up space") == "ok", "release Space")
            playing = picture(motion)
            check(not playing["photo_animation_paused"], "held Space paused both slideshow and animation")
            key(session, "space")
            wait(lambda: interaction(session), lambda r: r["photo_animation_paused"], "pause animation")
            close_last_window(session, "photo shortcuts")
        db = root / "annotations.json"
        check(not db.exists() or not json.loads(db.read_text(encoding="utf-8")), "retained photo was annotated")
        check(all(p.read_bytes() == raw for p, raw in originals.items()), "picture files changed")
        return {"restored_zoom": True, "skipped_failed": True, "gallery_return": True,
                "held_space_stopped_slideshow_only": True, "next_space_paused_animation": True}


def check_shortcut_scope(binary, log):
    """Load the saved keymap into real GPUI windows. The workbench tests drive recording/reset."""
    profile = tempfile.TemporaryDirectory(prefix="iris-dynamic-keys-")
    with profile as folder:
        root = Path(folder)
        settings = root / "settings.conf"
        settings.write_text("auto_update=off\n", encoding="utf-8")
        keymap = root / "keymap.json"
        saved = json.dumps({"scheme": "iris_default", "overrides": {
            "preset:cinema": "space", "plugin:demo:play": "space"
        }}).encode()
        keymap.write_bytes(saved)
        with IrisHarnessSession(binary, profile=profile, log_path=log) as session:
            focus_test_window(session)
            check(reply(session, "preset-guard") == "true 0 0", "expected the default preset")
            key(session, "space")
            wait(lambda: reply(session, "preset-guard"), lambda state: state == "false 0 0",
                 "missing plugin releases Space to the cinema preset")
            close_last_window(session, "dynamic shortcut")
        check(re.search(r"(?m)^active_preset\s*=\s*cinema\s*$", settings.read_text(encoding="utf-8")),
              "Space did not activate cinema")
        check(keymap.read_bytes() == saved, "resolving a missing command rewrote the saved shortcuts")

    profile = tempfile.TemporaryDirectory(prefix="iris-keys-")
    with profile as root:
        root = Path(root)
        (root / "settings.conf").write_text("auto_update=off\n", encoding="utf-8")
        movie, audio = root / "test.mp4", root / "silence.wav"
        make_movie(movie, "testsrc2=")
        subprocess.run(["ffmpeg", "-v", "error", "-nostdin", "-f", "lavfi", "-i",
                        "anullsrc=r=44100:cl=stereo", "-t", "30", str(audio)], check=True)
        album = root / "album"
        album.mkdir()
        first, second = album / "1.png", album / "2.png"
        for path, color in [(first, "blue"), (second, "red")]:
            subprocess.run(["ffmpeg", "-v", "error", "-nostdin", "-f", "lavfi", "-i",
                            f"color=c={color}:s=200x120", "-frames:v", "1", str(path)], check=True)
        keymap = root / "keymap.json"
        keymap.write_text(json.dumps({"scheme": "iris_default", "overrides": {
            "frame_forward": "space"
        }}), encoding="utf-8")
        with IrisHarnessSession(binary, profile=profile, log_path=log) as session:
            focus_test_window(session)
            session.open_and_wait(movie)
            check(session.pause_playback(), "could not pause test video")
            wait(lambda: session.get_prop("pause"), lambda p: p == "yes", "paused video")
            count = interaction(session)["pause_dispatches"]
            before = number(session, "time-pos")
            key(session, "space")
            after = wait(lambda: number(session, "time-pos"),
                         lambda t: t is not None and t > before, "one video frame")
            check(abs(after - before - 0.25) < 0.01 and session.get_prop("pause") == "yes",
                  f"expected one paused 4 fps step, got {before} to {after}")
            check(interaction(session)["pause_dispatches"] == count, "step also toggled pause")

            previous = int(reply(session, f"open {audio}"))
            wait(lambda: interaction(session), lambda r: (
                r["committed_generation"] != previous and r["media_ready"] and r["viewport_focus"]
                and at_path(session, audio) and session.get_prop("audio-params/samplerate") == "44100"
            ), "audio committed and focused")
            check(session.pause_playback(), "could not pause test audio")
            wait(lambda: session.get_prop("pause"), lambda p: p == "yes", "paused audio")
            for expected in ("no", "yes"):
                key(session, "space")
                wait(lambda: session.get_prop("pause"), lambda p: p == expected, "audio toggle")
            session.open_and_wait(first)
            key(session, "space")
            wait(lambda: session.media_is_ready(second), bool, "next picture")
            check(interaction(session)["pause_dispatches"] == count + 2, "unexpected pause target")
            close_last_window(session, "shortcut scope")
        return {"cold_start_preset": "cinema", "video_frame_seconds": after - before,
                "audio_toggles": 2, "photo": second.name}


def check_window_geometry(binary, log):
    """Check Enter and cover fitting against the actual startup and user rectangles."""
    profile = tempfile.TemporaryDirectory(prefix="iris-geometry-")
    with profile as folder:
        root = Path(folder)
        (root / "settings.conf").write_text(
            "auto_update=off\naudio_device=null\nmuted=true\nmusic_fit_window=true\n", encoding="utf-8")
        for name, cover in (("square", "600x600"), ("second", "800x800"), ("wide", "960x540"), ("plain", None)):
            args = ["ffmpeg", "-v", "error", "-nostdin", "-f", "lavfi", "-i", "anullsrc=r=44100:cl=stereo"]
            if cover:
                # Limit the source to one frame. An output frame limit can end the audio early.
                args += ["-f", "lavfi", "-i", f"testsrc2=s={cover}:r=1:d=1", "-map", "0:a", "-map", "1:v",
                         "-c:v", "mjpeg", "-disposition:v", "attached_pic"]
            subprocess.run([*args, "-t", "60", "-c:a", "aac", str(root / f"{name}.m4a")], check=True, timeout=40)

        with IrisHarnessSession(binary, profile=profile, log_path=log) as session:
            focus_test_window(session)

            def matches(rect, expected):
                return all(abs(rect[k] - expected[k]) <= 2 for k in ("x", "y", "w", "h"))

            def settled(label, accept):
                last = since = None

                def ready(rect):
                    nonlocal last, since
                    if rect != last:
                        last, since = rect, time.monotonic()
                    return rect and accept(rect) and time.monotonic() - since >= 0.5

                return wait(lambda: interaction(session)["window_bounds"], ready, label, timeout=10, interval=0.06)

            def enter(fullscreen):
                key(session, "enter")
                expected = f" fullscreen={str(fullscreen).lower()} "
                wait(lambda: reply(session, "state"), lambda line: expected in line, expected, timeout=12)
                if sys.platform == "darwin":
                    # AppKit reports the new flag before its Space animation ends.
                    time.sleep(1.25)

            check(not interaction(session)["media_ready"], "expected an empty window")
            initial = settled("startup", lambda r: min(r["w"], r["h"]) > 0)
            # An untouched window cycles directly back to fullscreen after its first return.
            for _ in range(2):
                enter(True)
                enter(False)
                settled("default center", lambda r: matches(r, initial))

            w, h = max(480, round(initial["w"] * .75)), max(300, round(initial["h"] * .75))
            session.resize(w, h)
            custom = settled("user resize", lambda r: abs(r["w"] - w) <= 2 and abs(r["h"] - h) <= 2)
            check(not matches(custom, initial), "display too small for a distinct custom size")
            enter(True)
            enter(False)
            settled("center from custom", lambda r: matches(r, initial))
            key(session, "enter")
            settled("restore custom", lambda r: matches(r, custom))
            check(" fullscreen=false " in reply(session, "state"), "custom must stay windowed")

            def song(name, accept):
                path = root / f"{name}.m4a"
                previous = int(reply(session, f"open {path}"))
                wait(lambda: interaction(session), lambda r: (
                    r["committed_generation"] != previous and r["media_ready"] and at_path(session, path)
                    and session.get_prop("audio-params/samplerate") == "44100"
                ), f"committed {name}", timeout=15)
                check(session.pause_playback(), f"pause {name}")
                return settled(name, accept)

            square = song("square", lambda r: abs(r["w"] - 520) <= 2 and r["h"] >= r["w"])
            song("second", lambda r: matches(r, square))
            chrome = square["h"] - square["w"]
            wide = song("wide", lambda r: abs(r["w"] / max(1, r["h"] - chrome) - 16 / 9) < .035)
            restored = song("plain", lambda r: matches(r, custom))
            close_last_window(session, "window geometry")
            return dict(initial=initial, custom=custom, square=square, wide=wide, restored=restored)


def check_startup_recovery(binary):
    """Exercise the real profile lock and noninteractive crash-loop choice."""
    results = {}
    for mode in ("normal", "explicit", "crash_loop", "damaged"):
        profile = tempfile.TemporaryDirectory(prefix="iris-recovery-")
        with profile as folder:
            root = Path(folder)
            health = root / "startup-health.json"
            damaged = b'{"version":1,'
            if mode == "crash_loop":
                health.write_text(json.dumps(dict(version=1, consecutive_incomplete_starts=1,
                                                  in_progress=True, in_progress_pid=999999,
                                                  in_progress_started_ms=1, last_success_ms=None)),
                                  encoding="utf-8")
            elif mode == "damaged":
                health.write_bytes(damaged)
            with IrisHarnessSession(binary, profile=profile, safe_mode=mode == "explicit") as session:
                reason = {"crash_loop": "Some(CrashLoopPrompt)", "explicit": "Some(CliFlag)"}.get(mode, "None")
                before = plugin_counters(session)
                check(before["reason"] == reason, before)
                codes = []
                if mode in ("normal", "explicit"):
                    env = {k: v for k, v in os.environ.items() if not k.startswith("IRIS_")}
                    env.update(IRIS_HEADLESS="1", IRIS_SETTINGS=str(root / "settings.conf"),
                               IRIS_PLUGINS_V2=str(root / "plugins-v2"), IRIS_LOG_DIR=str(root / "logs"),
                               IRIS_TEST_VAULT=str(root / "vault.json"))
                    for flags in ([], ["--safe-mode"]):
                        code = subprocess.run([binary, *flags], env=env, capture_output=True, timeout=15).returncode
                        check(code == (0 if flags else 1), f"unexpected second launch status {code}")
                        codes.append(code)
                session.open_and_wait(ui["write_synthetic_test_png"](root / "local.png"))
                check(interaction(session)["photo_native"], "local playback after recovery")
                after = plugin_counters(session)
                check(after["reason"] == reason, "secondary launch changed primary mode")
                if reason != "None":
                    check(after["safe"] == "true" and not any(
                        after[k] for k in ("compiles", "instances", "calls", "active", "standby")
                    ), after)
                results[mode] = dict(counters=after, second_launch_exit_codes=codes)
                close_last_window(session, f"recovery/{mode}")
            if mode == "damaged":
                check(health.read_bytes() == damaged, "startup overwrote damaged health data")
    return results


def check_workbench_windows(session, examples, movie):
    """Real mpv sessions with independent workbenches and a single timed playback owner."""
    dial, cinema = "example.amber-dial", "example.deep-cinema"
    for plugin in (dial, cinema):
        session.install_dev_plugin(examples / (plugin + ".irisplugin"), expected_plugin_id=plugin)

    def workbench(plugin, count):
        wait(lambda: reply(session, "workbench"), lambda r: r == f"{plugin} false {count}",
             f"{plugin} with {count} native windows")

    def enter(plugin, count):
        reply(session, "workbench open " + plugin)
        wait(lambda: reply(session, "workbench"), lambda r: r == f"- true {count}", "consent")
        key(session, "enter")
        workbench(plugin, count)

    def paused(expected):
        wait(lambda: session.get_prop("pause"), lambda p: p == ("yes" if expected else "no"),
             "paused" if expected else "playing")

    def position():
        return number(session, "time-pos")

    def advancing(seconds=0.25):
        paused(False)
        start = wait(position, lambda t: t is not None, "initial playback position")
        wait(position, lambda t: t is not None and t > start + seconds, "playback advancing")

    def new_window(previous):
        check(reply(session, "new-window") == "ok", "new window failed")
        return wait(lambda: interaction(session)["window_id"], lambda w: w != previous, "new window")

    def close_to(count):
        check(reply(session, "close-window") == "ok", "close window failed")
        wait(lambda: json.loads(reply(session, "windows")), lambda ws: len(ws) == count, "primary count")

    primary = interaction(session)["window_id"]
    session.open_and_wait(movie)
    session.resize(1000, 672)
    enter(dial, 1)
    advancing()
    secondary = new_window(primary)
    other = movie.with_name("second.mp4")
    shutil.copyfile(movie, other)
    session.open_and_wait(other)
    session.send("mpv seek 15 absolute+exact")
    wait(position, lambda p: p is not None and p >= 14.6, "second media seek")
    enter(cinema, 2)
    advancing()
    focus_window(session, primary)
    workbench(dial, 2)
    paused(True)
    at_pause = position()
    for _ in range(2):
        reply(session, "workbench aux lyrics")
        workbench(dial, 3)
    focus_window(session, secondary)
    workbench(cinema, 3)
    for fullscreen in ("true", "false"):
        key(session, "f")
        wait(lambda: reply(session, "state"), lambda r: f" fullscreen={fullscreen} " in r,
             "fullscreen " + fullscreen)
        # AppKit updates the flag before the Space transition finishes.
        # Check sustained playback across the animation before toggling again.
        advancing(1.25)
    focus_window(session, primary)
    workbench(dial, 3)
    check(abs(position() - at_pause) < 0.4, "paused media advanced in the background")
    key(session, "space")
    advancing()
    focus_window(session, secondary)
    paused(True)
    other_pause = position()
    check(other_pause >= 14.6, "second window lost its media")
    # A native photo must not claim playback, even in a newly focused window.
    new_window(secondary)
    session.open_and_wait(ui["write_synthetic_test_png"](session.private_dir / "photo.png"))
    check(interaction(session)["photo_native"], "expected native photo")
    close_to(2)
    focus_window(session, primary)
    workbench(dial, 3)
    advancing()
    reply(session, "workbench exit")
    workbench("-", 2)
    advancing()
    focus_window(session, secondary)
    workbench(cinema, 2)
    paused(True)
    check(abs(position() - other_pause) < 0.4, "photo or workbench exit changed sibling playback")
    close_to(1)
    focus_window(session, primary)
    workbench("-", 1)
    advancing()
    close_last_window(session, "workbench/windows")
    return dict(first_paused_s=at_pause, second_paused_s=other_pause, photo_kept_playback=True,
                fullscreen_roundtrip=True, lyrics_closed=True, last_window_exit=True)


def check_workbench_subtitle(session, examples, movie):
    """Contract 3 E2E: deep-cinema + component_slots + subtitle-translator + LocalOnly submit."""
    cinema_id = "example.deep-cinema"
    remote_id = "example.subtitle-translator"
    slot_id = subtitle_fixtures["SLOT_PLUGIN_ID"]
    local_id = subtitle_fixtures["LOCAL_TRANSLATOR_PLUGIN_ID"]
    local_label = subtitle_fixtures["LOCAL_TRANSLATOR_LABEL"]
    local_disclosure = subtitle_fixtures["LOCAL_TRANSLATOR_DISCLOSURE"]
    remote_endpoint = "https://translate-a.example.invalid/v1/translate"
    secret_line = "IRIS-E2E-SUBTITLE-PLAINTEXT-SENTINEL-90731"

    def state():
        return workbench_document(session)

    def find_button(snap, *, plugin_id, node_id, in_slot):
        for btn in snap["buttons"]:
            if (btn["plugin_id"] == plugin_id and btn["id"] == node_id
                    and btn["in_slot"] == in_slot and btn["bounds"]):
                return btn
        return None

    def zero_wasm(counters):
        return (counters["compiles"] == 0 and counters["instances"] == 0
                and counters["calls"] == 0 and counters["active"] == 0
                and counters["standby"] == 0)

    def dormant_wasm(counters):
        # Package review validates Wasm before install approval, so `compiles`
        # may be non-zero in the install session while runtime stays Dormant.
        return (counters["instances"] == 0 and counters["calls"] == 0
                and counters["active"] == 0 and counters["standby"] == 0)

    def assert_no_plaintext_leaked():
        for path in [session.log_path, *(session.private_dir / "logs").glob("*")]:
            if path.is_file():
                text = path.read_text(encoding="utf-8", errors="replace")
                check(secret_line not in text, f"subtitle plaintext leaked to {path.name}")

    # Capture built-in "graphite" theme hex before switching the window to "daylight"
    # so fixed-theme modal isolation is checked against the live host theme palette.
    show_test_window(session)
    session.resize(1140, 720)
    graphite = state()
    graphite_colors = (graphite["window_theme_bg"], graphite["window_panel_bg"])
    check(reply(session, "set_theme daylight") == "daylight ok", "switch to daylight theme")
    daylight = wait(
        state,
        lambda s: (s["window_theme_bg"], s["window_panel_bg"]) != graphite_colors,
        "daylight window theme tokens",
    )

    # Stage isolated media files (with sidecar SRT for sub_video, none for other_video)
    # and pure-Python temp-dir plugin fixtures (never touching Resources/Plugins/).
    fixtures_dir = session.private_dir / "subtitle-fixtures"
    slot_pkg = subtitle_fixtures["build_component_slot_fixture"](fixtures_dir)
    local_pkg = subtitle_fixtures["build_local_only_translator_fixture"](fixtures_dir)

    sub_dir = session.private_dir / "subtitle-media"
    sub_dir.mkdir(parents=True, exist_ok=True)
    sub_video = sub_dir / "clip-sub.mp4"
    shutil.copyfile(movie, sub_video)
    (sub_dir / "clip-sub.en.srt").write_text(
        f"1\n00:00:00,500 --> 00:00:04,500\n{secret_line}\n",
        encoding="utf-8",
    )
    other_dir = session.private_dir / "other-media"
    other_dir.mkdir(parents=True, exist_ok=True)
    other_video = other_dir / "clip-other.mp4"
    shutil.copyfile(movie, other_video)

    # 1. Install declarative deep-cinema + component_slots plugin (zero Wasm executed).
    session.install_dev_plugin((examples / f"{cinema_id}.irisplugin").resolve(), expected_plugin_id=cinema_id)
    session.install_dev_plugin(slot_pkg, expected_plugin_id=slot_id)
    check(zero_wasm(plugin_counters(session)), "declarative install must execute zero Wasm")

    # 2. Enter deep-cinema (approve first-entry consent) and open local video with SRT.
    reply(session, f"workbench open {cinema_id}")
    wait(lambda: reply(session, "workbench"), lambda v: v == "- true 1", "cinema consent")
    key(session, "enter")
    wait(lambda: reply(session, "workbench"), lambda v: v == f"{cinema_id} false 1", "cinema active")
    session.open_and_wait(sub_video)
    check(session.pause_playback(), "pause subtitle clip")
    wait(lambda: session.get_prop("pause"), lambda p: p == "yes", "subtitle clip paused")

    # 3. Verify player page, readable SRT track, disabled translate buttons before any
    # translator is installed, and compact inline mounting of the media.tools slot.
    ready = wait(state, lambda s: (
        s["active_workbench"] == cinema_id
        and s["page"] == "player"
        and any(t["external"] and t["is_text_codec"] and t["readable"] and t["selected"]
                for t in s["subtitle_tracks"])
        and find_button(s, plugin_id=cinema_id, node_id="translate", in_slot=False) is not None
        and (transport := find_button(s, plugin_id=slot_id, node_id="transport", in_slot=True)) is not None
        and not transport["disabled"]
        and find_button(s, plugin_id=slot_id, node_id="slot-translate", in_slot=True) is not None
    ), "deep-cinema player with SRT track and mounted media.tools component slot")
    source_track = next(
        t for t in ready["subtitle_tracks"]
        if t["external"] and t["is_text_codec"] and t["readable"] and t["selected"]
    )
    translate_btn = find_button(ready, plugin_id=cinema_id, node_id="translate", in_slot=False)
    cinema_transport = find_button(ready, plugin_id=cinema_id, node_id="transport", in_slot=False)
    slot_transport = find_button(ready, plugin_id=slot_id, node_id="transport", in_slot=True)
    slot_translate = find_button(ready, plugin_id=slot_id, node_id="slot-translate", in_slot=True)
    check(cinema_transport is not None, "deep-cinema transport button missing")
    check(translate_btn["disabled"] and slot_translate["disabled"],
          "translate buttons must be disabled before installing any translator")
    # Inline component slot must stay compact beside deep-cinema controls (not w_full).
    check(slot_transport["bounds"]["w"] < 300
          and slot_transport["bounds"]["x"] >= translate_btn["bounds"]["x"] + translate_btn["bounds"]["w"] - 1,
          f"component slot layout overlapped or stretched: {slot_transport} vs {translate_btn}")

    # Clicking the mounted component-slot button must toggle real playback cleanly.
    for expected in ("no", "yes"):
        click(session, slot_transport["bounds"])
        wait(lambda: session.get_prop("pause"), lambda p: p == expected,
             f"slot transport click -> pause={expected}")

    # Clicking disabled translate button must NOT open a modal.
    click(session, translate_btn["bounds"])
    check(state()["modal"] is None, "disabled translate button opened a modal")

    # 4. Install HostMediated example.subtitle-translator (stays Dormant: 0 instances/calls).
    session.install_dev_plugin((examples / f"{remote_id}.irisplugin").resolve(), expected_plugin_id=remote_id)
    counters = plugin_counters(session)
    check(dormant_wasm(counters), f"subtitle-translator must stay Dormant on install: {counters}")
    enabled_snap = wait(state, lambda s: (
        any(tr["plugin_id"] == remote_id for tr in s["translators"])
        and (tb := find_button(s, plugin_id=cinema_id, node_id="translate", in_slot=False)) is not None
        and not tb["disabled"]
        and (sb := find_button(s, plugin_id=slot_id, node_id="slot-translate", in_slot=True)) is not None
        and not sb["disabled"]
    ), "translate buttons enabled after installing subtitle-translator")
    translate_btn = find_button(enabled_snap, plugin_id=cinema_id, node_id="translate", in_slot=False)

    # 5. Click deep-cinema's translate button -> verify fixed-theme "graphite" modal,
    # endpoint & disclosure, single-route selection, required target_lang, and Esc cancel.
    click(session, translate_btn["bounds"])
    modal_snap = wait(state, lambda s: (
        s["modal"] is not None
        and s["modal"]["theme_window_bg"] is not None
        and s["modal"]["cancel_bounds"] is not None
        and s["modal"]["submit_bounds"] is not None
        and any(lang["code"] == "zh-Hans" and lang["bounds"] for lang in s["modal"]["languages"])
    ), "host-trusted subtitle transfer modal")
    modal = modal_snap["modal"]
    check((modal["theme_window_bg"], modal["theme_panel"]) == graphite_colors,
          f"modal did not use fixed graphite theme: {modal['theme_window_bg']} vs {graphite_colors}")
    check(modal["theme_window_bg"] != daylight["window_theme_bg"],
          "fixed graphite modal matched active daylight window theme")
    check(modal["track_id"] == source_track["id"] and modal["track_revision"] == source_track["revision"],
          f"modal track binding mismatch: {modal} vs {source_track}")
    check(len(modal["routes"]) == 1 and modal["selected"] == 0, modal["routes"])
    route0 = modal["routes"][0]
    check(route0["plugin_id"] == remote_id
          and route0["mode"] == "host_mediated"
          and route0["destination"] == remote_endpoint
          and route0["disclosure"] and "translate-a.example.invalid" in route0["disclosure"],
          f"unexpected HostMediated route disclosure: {route0}")
    check(modal["target_lang"] is None and not modal["can_submit"],
          "modal must require explicit target language before submit")

    # Pressing Enter before picking a target language must NOT submit or close the modal.
    key(session, "enter")
    after_empty_enter = state()
    check(after_empty_enter["modal"] is not None and not after_empty_enter["modal"]["can_submit"],
          "Enter without target_lang dismissed or submitted modal")
    counters = plugin_counters(session)
    check(dormant_wasm(counters), f"Enter without target_lang woke translator: {counters}")

    # Select target language, then cancel with Escape -> 0 transfers, 0 Wasm calls.
    zh_chip = next(lang for lang in modal["languages"] if lang["code"] == "zh-Hans")
    click(session, zh_chip["bounds"])
    wait(state, lambda s: (
        s["modal"] is not None and s["modal"]["target_lang"] == "zh-Hans" and s["modal"]["can_submit"]
    ), "target_lang zh-Hans selected")
    key(session, "escape")
    wait(state, lambda s: s["modal"] is None and not s["modal_scene"], "modal dismissed by Escape")
    counters = plugin_counters(session)
    check(dormant_wasm(counters), f"cancelled modal must execute 0 Wasm calls: {counters}")

    # 6. Click Cancel button from modal opened via component slot -> 0 transfers, 0 Wasm calls;
    # then Stale-context guard A: reopen via component slot, select language, switch media ->
    # automatically dismisses the stale modal with 0 transfers.
    slot_btn = find_button(state(), plugin_id=slot_id, node_id="slot-translate", in_slot=True)
    click(session, slot_btn["bounds"])
    modal_cancel = wait(state, lambda s: (
        s["modal"] is not None and s["modal_scene"] and s["modal"]["cancel_bounds"] is not None
    ), "subtitle modal opened via component slot for cancel button")["modal"]
    click(session, modal_cancel["cancel_bounds"])
    wait(state, lambda s: s["modal"] is None and not s["modal_scene"],
         "modal dismissed by Cancel button")
    counters = plugin_counters(session)
    check(dormant_wasm(counters), f"Cancel button click woke translator: {counters}")

    slot_btn = find_button(state(), plugin_id=slot_id, node_id="slot-translate", in_slot=True)
    click(session, slot_btn["bounds"])
    modal_slot = wait(state, lambda s: (
        s["modal"] is not None and s["modal_scene"]
        and any(lang["code"] == "zh-Hans" and lang["bounds"] for lang in s["modal"]["languages"])
    ), "subtitle modal opened via component slot")["modal"]
    click(session, next(lang["bounds"] for lang in modal_slot["languages"] if lang["code"] == "zh-Hans"))
    wait(state, lambda s: s["modal"] is not None and s["modal"]["can_submit"], "slot modal armed")
    session.open_and_wait(other_video)
    check(session.pause_playback(), "pause other clip")
    wait(lambda: session.get_prop("pause"), lambda p: p == "yes", "other clip paused")
    wait(state, lambda s: s["modal"] is None and not s["modal_scene"],
         "media switch dismissed stale subtitle modal")
    counters = plugin_counters(session)
    check(dormant_wasm(counters), f"media switch guard leaked transfer: {counters}")

    # 7. Stale-context guard B: open sub_video again, open modal, select language, then
    # exit workbench -> modal is dismissed with 0 transfers.
    session.open_and_wait(sub_video)
    check(session.pause_playback(), "pause sub clip before workbench exit guard")
    wait(lambda: session.get_prop("pause"), lambda p: p == "yes", "sub clip paused again")
    ready2 = wait(state, lambda s: (
        s["page"] == "player"
        and not s["modal_scene"]
        and (tb := find_button(s, plugin_id=cinema_id, node_id="translate", in_slot=False)) is not None
        and not tb["disabled"]
    ), "translate button ready for workbench exit guard")
    click(session, find_button(ready2, plugin_id=cinema_id, node_id="translate", in_slot=False)["bounds"])
    modal_wb = wait(state, lambda s: (
        s["modal"] is not None and s["modal_scene"]
        and any(lang["code"] == "zh-Hans" and lang["bounds"] for lang in s["modal"]["languages"])
    ), "subtitle modal before workbench exit")["modal"]
    click(session, next(lang["bounds"] for lang in modal_wb["languages"] if lang["code"] == "zh-Hans"))
    wait(state, lambda s: s["modal"] is not None and s["modal"]["can_submit"], "modal armed before exit")
    reply(session, "workbench exit")
    wait(state, lambda s: s["active_workbench"] is None and s["modal"] is None and not s["modal_scene"],
         "workbench exit dismissed stale subtitle modal")
    counters = plugin_counters(session)
    check(dormant_wasm(counters), f"workbench exit guard leaked transfer: {counters}")

    # 8. Real end-to-end confirm/submit flow via safe LocalOnly fixture (never weakening
    # HostMediated HTTPS/pinned-endpoint checks): re-enter deep-cinema (already consented),
    # install test.local-translator, verify 2 routes -> selected is None, select LocalOnly
    # route + target language "ja", click Submit, and verify independent translated track!
    reply(session, f"workbench open {cinema_id}")
    wait(lambda: reply(session, "workbench"), lambda v: v == f"{cinema_id} false 1",
         "re-enter consented cinema workbench")
    session.open_and_wait(sub_video)
    check(session.pause_playback(), "pause sub clip for LocalOnly submit")
    wait(lambda: session.get_prop("pause"), lambda p: p == "yes", "sub clip paused for submit")
    session.install_dev_plugin(local_pkg, expected_plugin_id=local_id)
    counters = plugin_counters(session)
    check(dormant_wasm(counters), f"LocalOnly translator must stay Dormant until submit: {counters}")

    two_route_ready = wait(state, lambda s: (
        s["page"] == "player"
        and len(s["translators"]) == 2
        and (tb := find_button(s, plugin_id=cinema_id, node_id="translate", in_slot=False)) is not None
        and not tb["disabled"]
    ), "two subtitle translators ready")
    before_tracks = list(two_route_ready["subtitle_tracks"])
    before_ids = {t["id"] for t in before_tracks}
    click(session, find_button(two_route_ready, plugin_id=cinema_id, node_id="translate", in_slot=False)["bounds"])
    multi_modal = wait(state, lambda s: (
        s["modal"] is not None
        and len(s["modal"]["routes"]) == 2
        and all(r["bounds"] for r in s["modal"]["routes"])
        and any(lang["code"] == "ja" and lang["bounds"] for lang in s["modal"]["languages"])
        and s["modal"]["submit_bounds"] is not None
    ), "multi-route subtitle modal")["modal"]
    # Security invariant: when 2+ routes exist, host NEVER pre-selects a translator!
    check(multi_modal["selected"] is None and not multi_modal["can_submit"],
          f"multi-route modal pre-selected a route: {multi_modal}")
    local_route = next(r for r in multi_modal["routes"] if r["plugin_id"] == local_id)
    check(local_route["mode"] == "local_only"
          and local_route["destination"] is None
          and local_route["disclosure"] == local_disclosure,
          f"unexpected LocalOnly route metadata: {local_route}")

    # Pick LocalOnly route (wait for painted reflow with summary card; still cannot submit).
    click(session, local_route["bounds"])
    after_route = wait(state, lambda s: (
        s["modal"] is not None
        and s["modal"]["selected"] == local_route["index"]
        and any(r["index"] == local_route["index"] and r["painted_selected"]
                for r in s["modal"]["routes"])
        and any(lang["code"] == "ja" and lang["bounds"] for lang in s["modal"]["languages"])
    ), "LocalOnly route painted selected")["modal"]
    check(not after_route["can_submit"] and not after_route["submit_painted_enabled"],
          "submit enabled before choosing target_lang")

    # Pick target language "ja", wait for painted enabled Submit button, then click Submit.
    ja_chip = next(lang for lang in after_route["languages"] if lang["code"] == "ja")
    click(session, ja_chip["bounds"])
    armed = wait(state, lambda s: (
        s["modal"] is not None
        and s["modal"]["selected"] == local_route["index"]
        and s["modal"]["target_lang"] == "ja"
        and s["modal"]["can_submit"]
        and s["modal"]["submit_painted_enabled"]
        and s["modal"]["submit_bounds"] is not None
    ), "LocalOnly route + ja target painted armed")["modal"]
    click(session, armed["submit_bounds"])

    # Wait for modal close, on-demand Wasm activation of ONLY the chosen LocalOnly translator,
    # and independent translated subtitle track attachment alongside the original track.
    wait(state, lambda s: s["modal"] is None and not s["modal_scene"], "modal closed after submit")
    counters_after = wait(
        lambda: plugin_counters(session),
        lambda c: c["instances"] == 1 and c["calls"] >= 1,
        "LocalOnly translator on-demand execution",
        timeout=30,
        interval=0.05,
    )
    attached = wait(state, lambda s: any(
        t["id"] not in before_ids and t["lang"] == "ja" and local_label in t["title"]
        for t in s["subtitle_tracks"]
    ), "independent translated subtitle track attached", timeout=15, interval=0.05)
    new_tracks = [t for t in attached["subtitle_tracks"] if t["id"] not in before_ids]
    check(len(new_tracks) == 1, f"expected 1 translated track, got {new_tracks}")
    check(any(t["id"] == source_track["id"] for t in attached["subtitle_tracks"]),
          "original source subtitle track was replaced instead of preserved")
    assert_no_plaintext_leaked()

    reply(session, "workbench exit")
    wait(state, lambda s: s["active_workbench"] is None, "clean exit from deep-cinema")
    return {
        "fixed_graphite_modal": True,
        "component_slot_mounted": True,
        "component_slot_toggle_playback": True,
        "disabled_without_translator": True,
        "host_mediated_endpoint_disclosed": remote_endpoint,
        "escape_cancel_zero_transfers": True,
        "cancel_button_zero_transfers": True,
        "media_switch_dismissed_stale_modal": True,
        "workbench_exit_dismissed_stale_modal": True,
        "multi_route_unselected_by_default": True,
        "local_only_submit_attached_track": {
            "id": new_tracks[0]["id"],
            "lang": new_tracks[0]["lang"],
            "title": new_tracks[0]["title"],
            "total_sub_tracks": len(attached["subtitle_tracks"]),
        },
        "translator_counters": counters_after,
        "plaintext_leaked": False,
    }


def check_workbench_components(session, examples, movie):
    """Exercise live, independently packaged tools via prepaint bounds and real input."""
    provider = "example.watch-stats"
    session.resize(1180, 720)
    show_test_window(session)

    def buttons():
        return workbench_document(session)["buttons"]

    def button(name):
        def read():
            return next((b for b in buttons() if b["plugin_id"] == provider
                         and b["id"] == name and b["in_slot"] and b["bounds"] and not b["disabled"]), None)
        return wait(read, bool, f"visible {name} button")["bounds"]

    def component():
        return next((v for v in json.loads(reply(session, "workbench-components"))
                     if v["plugin"] == provider), None)

    def confirmed(previous):
        return wait(component, lambda v: v and v["status"] == "Confirmed(Applied)"
                    and int(v["revision"]) > int(previous["revision"]), "acknowledgement and projection")

    result = {}
    local = session.private_dir / "timer.mp4"
    shutil.copyfile(movie, local)
    for index, layout in enumerate(("example.deep-cinema", "example.skyline")):
        session.install_dev_plugin(examples / (layout + ".irisplugin"), expected_plugin_id=layout)
        reply(session, f"workbench open {layout}")
        wait(lambda: reply(session, "workbench"), lambda v: v == "- true 1", "workbench consent")
        key(session, "enter")
        wait(lambda: reply(session, "workbench"), lambda v: v == f"{layout} false 1", "workbench ready")
        if not index:
            session.open_and_wait(local)
            wait(lambda: video_rect(session), bool, "cinema video")
            check(not any(b["plugin_id"] == provider for b in buttons()), "tool installed prematurely")
            session.install_dev_plugin(examples / (provider + ".irisplugin"), expected_plugin_id=provider)
        check(session.pause_playback(), "pause timer fixture")
        wait(lambda: session.get_prop("pause"), lambda v: v == "yes", "paused timer fixture")
        enable = button("watch_tools")
        if not index:
            check(plugin_counters(session)["instances"] == 0, "discovery woke Wasm")
        click(session, enable)
        initial = wait(component, lambda v: v and v["status"] == "Ready" and v["values"].get("watched_ms") == "0",
                       f"first confirmed zero timer in {layout}")
        visible = button("reset_timer")
        _, y, _, h = wait(lambda: video_rect(session), bool, "visible video")
        check(visible["y"] < y if index else visible["y"] >= y + h - 2, f"unexpected slot position {visible}")
        if index:
            check(visible["x"] > 500, "header should align to the right")
        check(reply(session, "mpv set pause no").endswith("ok"), "resume playback")
        wait(lambda: session.get_prop("pause"), lambda v: v == "no", "resume timer fixture")
        running = wait(component, lambda v: v and int(v["values"]["watched_ms"]) >= 1000, "timer accumulation")
        rendered = session.query_ui_json()["renders"]
        check(session.pause_playback(), "pause before reset")
        # mpv acknowledges the command before Watch Stats projects the pause.
        # The previous frame can still point at a running timer.
        wait(lambda: reply(session, "state"), lambda s: " paused=true " in s, "host paused before reset")
        previous = wait(component, lambda v: v and int(v["revision"]) > int(running["revision"]),
                        "timer projection after pause")
        wait(session.query_ui_json, lambda s: s["renders"] > rendered, "timer controls after pause")
        click(session, button("reset_timer"))
        reset = confirmed(previous)
        check(reset["values"]["watched_ms"] == "0", reset)
        click(session, button("hud"))
        on = confirmed(reset)
        check(on["overlay"] and on["values"]["hud_enabled"], on)
        click(session, button("hud"))
        off = confirmed(on)
        check(not off["overlay"] and not off["values"]["hud_enabled"], off)
        for width in (564, 1180):
            session.resize(width, 720)
            button("reset_timer")
            check(video_rect(session), "tool displaced the video")
        result[layout] = dict(enable=enable, reset=visible, first=initial, applied=reset, hud_on=on, hud_off=off)
        reply(session, "workbench exit")
        wait(lambda: reply(session, "workbench"), lambda v: v == "- false 1", "native player")
        # Active counts every allocated control store, including standby stores.
        result[layout]["released"] = wait(lambda: plugin_counters(session),
                                          lambda c: c["active"] == c["standby"], "temporary use released")
        check(session.media_is_ready(local), "tool exit unloaded video")
    result["capacity"] = check_tool_capacity(session, examples, buttons, local)
    return result


def check_tool_capacity(session, examples, buttons, movie):
    """Six matching packages and one incompatible slot. Opening the chooser must stay passive."""
    with zipfile.ZipFile(examples / "example.watch-stats.irisplugin") as source:
        manifest = json.loads(source.read("plugin.json"))
        manifest["component_slots"][0]["title"] = (
            "Viewing information for this session and playback time elapsed in the current player window (test translation)")
        for index in range(4):
            pid = f"addon.timer{index}"
            manifest["id"] = pid
            path = session.private_dir / f"{pid}.irisplugin"
            with zipfile.ZipFile(path, "w") as archive:
                archive.writestr("plugin.json", json.dumps(manifest))
                for item in source.namelist():
                    if item != "plugin.json":
                        archive.writestr(item, source.read(item))
            session.install_dev_plugin(path, expected_plugin_id=pid)

    # An independent declarative provider reuses the local identifiers. Its button
    # must still be a host action. A non-matching purpose must never join the list.
    for pid, kind in (("addon.quick", "media.tools"), ("addon.other", "study.tools")):
        path = session.private_dir / f"{pid}.irisplugin"
        with zipfile.ZipFile(path, "w") as archive:
            archive.writestr("plugin.json", json.dumps(dict(
                id=pid, name="Transport", version="1.0.0", protocol=2, abi=2,
                api_version="0.1.2", entry=None, permissions=[],
                component_slots=[dict(id="watch_tools", slot_kind=kind, view="assets/view.json",
                                      title="Quick playback")])))
            archive.writestr("assets/view.json", json.dumps(dict(
                kind="button", id="reset_timer", action="toggle_playback",
                label=dict(value="Play or pause"))))
        session.install_dev_plugin(path, expected_plugin_id=pid)

    def find(action, pid=None):
        return wait(buttons, lambda rows: any(b["action"] == action and (pid is None or b["plugin_id"] == pid)
                                             and b["bounds"] for b in rows), f"tool picker {action} {pid}")

    def hit(action, pid=None):
        rows = find(action, pid)
        click(session, next(b["bounds"] for b in rows if b["action"] == action
                            and (pid is None or b["plugin_id"] == pid)))

    def visible():
        return sorted({b["plugin_id"] for b in buttons() if b["in_slot"] and b["bounds"]
                       and b["action"] in ("enable_component", "toggle_playback")})

    def check_separate_targets():
        targets = [b["bounds"] for b in buttons() if b["in_slot"] and b["bounds"] and
                   b["action"] in ("enable_component", "toggle_playback", "more_components", "close_picker")]
        for i, first in enumerate(targets):
            for second in targets[:i]:
                check(any(first[axis] + first[size] <= second[axis] or second[axis] + second[size] <= first[axis]
                          for axis, size in (("x", "w"), ("y", "h"))), f"overlapping tool controls: {targets}")

    before = plugin_counters(session)
    reply(session, "workbench open example.skyline")
    state = wait(lambda: reply(session, "workbench"), lambda v: v in ("- true 1", "example.skyline false 1"),
                 "reopen skyline")
    if state == "- true 1":
        key(session, "enter")
    wait(lambda: reply(session, "workbench"), lambda v: v == "example.skyline false 1", "skyline ready")
    # Size the actual workbench, after restoring the previous host window.
    wide_window = session.resize(960, 640)["window"]
    print(f"Workbench tool capacity window {wide_window}", flush=True)
    wide = wait(visible, lambda v: len(v) == 3, f"three inline tools at {wide_window}")
    check(wide == ["addon.quick", "addon.timer0", "addon.timer1"], wide)
    check_separate_targets()
    check(session.pause_playback(), "pause capacity fixture")
    # The native install notification temporarily covers the middle of the header.
    wait(lambda: reply(session, "ui"), lambda text: "toast=None" in text, "installation notification dismissed")
    # Wait for the toast's hit-test layer to leave the last painted frame.
    check(session.snap(session.private_dir / "capacity.png"), "capacity frame")
    key(session, "tab")
    key(session, "enter")
    wait(lambda: session.get_prop("pause"), lambda v: v == "no", "independent transport control")
    hit("toggle_playback", "addon.quick")
    wait(lambda: session.get_prop("pause"), lambda v: v == "yes", "independent transport stops")
    hit("more_components")
    candidates = sorted(b["plugin_id"] for b in find("hide_component") if b["action"] == "hide_component")
    check(len(candidates) == 6 and "addon.other" not in candidates, candidates)
    hit("hide_component", "addon.quick")
    find("restore_component", "addon.quick")
    wait(visible, lambda v: "addon.quick" not in v and len(v) == 3, "hidden tool")
    check_separate_targets()
    hit("restore_component", "addon.quick")
    wait(visible, lambda v: v == wide, "restored tool")
    hit("first_component", "addon.timer3")
    wait(visible, lambda v: "addon.timer3" in v, "promoted tool")
    # Promotion must return focus to More. Escape from a picker row must also
    # restore that same button without changing playback or accepting a tool.
    check(reply(session, "key-press enter") == "ok", "activate More with Enter")
    find("close_picker")
    key(session, "tab")
    key(session, "escape")
    find("more_components")
    check(reply(session, "key-press space") == "ok", "reopen More with Space")
    find("close_picker")
    hit("close_picker")
    find("more_components")
    check(session.get_prop("pause") == "yes", "picker restored focus to playback")
    narrow_window = session.resize(564, 640)["window"]
    narrow = wait(visible, lambda v: v == ["addon.timer3"], f"one narrow tool at {narrow_window}")
    hit("more_components")
    find("close_picker")
    check_separate_targets()
    hit("close_picker")
    find("more_components")
    after = plugin_counters(session)
    check(after["instances"] == before["instances"] and after["calls"] == before["calls"],
          f"chooser woke a provider {before} {after}")
    check(video_rect(session) and session.media_is_ready(movie), "capacity displaced video")
    reply(session, "workbench exit")
    wait(lambda: reply(session, "workbench"), lambda v: v == "- false 1", "capacity exit")
    return dict(wide=wide, wide_window=wide_window, candidates=candidates,
                narrow=narrow, narrow_window=narrow_window, before=before, after=after)


def check_playback_desk(binary, examples):
    """Use the native control path and a muted, disposable profile. No media text in reports."""
    profile = tempfile.TemporaryDirectory(prefix="iris-playback-")
    with profile as folder:
        # This test measures decoded samples and the playback clock. A muted
        # Windows endpoint can still stall that clock in a remote session.
        (Path(folder) / "settings.conf").write_text(
            "muted=true\nvolume=0\nspeed_step=0.25\naudio_device=null\nauto_update=off\n", encoding="utf-8")
        with IrisHarnessSession(binary, profile=profile) as session:
            show_test_window(session)
            layout = "example.playback-desk"
            for plugin in ("example.virtual-audio", layout):
                session.install_dev_plugin(examples / (plugin + ".irisplugin"), expected_plugin_id=plugin)
            reply(session, f"workbench open {layout}")
            wait(lambda: reply(session, "workbench"), lambda v: v == "- true 1", "playback consent")
            key(session, "enter")
            wait(lambda: reply(session, "workbench"), lambda v: v == f"{layout} false 1", "playback desk")

            def document():
                return workbench_document(session)

            def view(page):
                marker = {"sources": "source", "catalog": "select", "selection": "play-group",
                          "album": "mute", "course": "subtitles", "queue": "order"}[page]
                wait(document, lambda v: v["page"] == page and any(
                    b["id"] == marker and b["bounds"] for b in v["buttons"]), f"painted {page}")

            def metrics():
                return json.loads(reply(session, "workbench-playback"))

            def button_bounds(name, index=0):
                def bounds():
                    hits = [b["bounds"] for b in document()["buttons"]
                            if b["id"] == name and b["bounds"] and not b["disabled"]]
                    return hits[index] if len(hits) > index else None
                return wait(bounds, bool, f"visible playback button {name}")

            def press(name, index=0):
                click(session, button_bounds(name, index))

            analysis = {}
            fixture = os.environ.get("IRIS_AUDIO_PROBE_FIXTURE")
            if fixture:
                # Reuse the HLS reference clip for an actual six-band reading.
                # Record deltas only. CPU and render counts are observations, not thresholds.
                usage = runpy.run_path(str(SCRIPTS / "benchmark-plugin-v2.py"))["sample_process_metrics"]
                check(session.get_prop("mute") == "yes" and number(session, "volume") == 0,
                      "expected isolated muted reference playback")
                session.open_and_wait(Path(fixture).resolve())
                session.resize(920, 660)
                # Video opens the layout's viewport page.
                view("course")
                press("nav-album")
                view("album")
                if session.get_prop("pause") == "yes":
                    press("play")
                wait(lambda: number(session, "time-pos"), lambda t: t and t > 0.2, "reference playback")

                def measure(stage, mode):
                    status = wait(metrics, lambda v: v["analysis"] == mode and
                                  v["sample"] == (mode != "Off") and v["spectrum"] == (mode == "Spectrum"),
                                  f"reference {stage}")
                    start = number(session, "time-pos")
                    renders = session.query_ui_json()["renders"]
                    _, _, cpu = usage(session.proc)
                    then = time.monotonic()
                    time.sleep(0.6)
                    elapsed = time.monotonic() - then
                    rss, _, after = usage(session.proc)
                    advanced = number(session, "time-pos") - start
                    check(advanced > 0, f"stalled reference during {stage}")
                    analysis[stage] = dict(mode=mode, bands=status["spectrum"],
                                           renders=session.query_ui_json()["renders"] - renders,
                                           wall_s=elapsed, playback_s=advanced, rss_bytes=rss,
                                           cpu_s=None if cpu is None or after is None else after - cpu)

                measure("unapproved", "Off")
                press("levels")
                measure("levels", "Levels")
                press("spectrum")
                measure("spectrum", "Spectrum")
                press("nav-course")
                view("course")
                measure("hidden", "Off")
                press("back")
                view("album")
                wait(metrics, lambda v: v["spectrum"], "visible spectrum resumes")
                press("spectrum")
                wait(metrics, lambda v: v["authorized"] == "Off" and not v["sample"], "analysis revoked")
                press("back")
                view("course")
                press("back")

            view("sources")
            press("source")
            view("catalog")
            # Both rows use the same template button. Releasing on a different
            # entry must cancel the press even though the queue did not change.
            first, second = button_bounds("add"), button_bounds("add", 1)
            for action, rect in (("drag-start", first), ("drag-move", second), ("drag-end", second)):
                x, y = rect["x"] + rect["w"] / 2, rect["y"] + rect["h"] / 2
                reply(session, f"{action} {x:.1f} {y:.1f}")
            check(metrics()["queued"] == 0, "cross-row release queued a different entry")
            press("select")
            view("selection")
            check(session.get_prop("mute") == "yes" and number(session, "volume") == 0,
                  "expected isolated muted player")
            press("play-group")
            view("album")
            initial = wait(metrics, lambda v: v.get("size") == 4 and v["source"] == 0 and v["rows"] == 2,
                           "confirmed source occurrence and timed text")
            check(initial["variant"] == 0 and not initial["sample"] and initial["analysis"] == "Off",
                  "unapproved sampling or missing stream feedback")
            wait(lambda: number(session, "time-pos"), lambda t: t and t >= 0.15, "running audio track")
            # The 8 kHz fixture supports per-channel levels only. A spectrum requires >=12 kHz.
            check(session.pause_playback(), "pause before granting analysis")
            wait(lambda: session.get_prop("pause"), lambda v: v == "yes", "paused audio")
            press("levels")
            granted = wait(metrics, lambda v: v["authorized"] == "Levels", "current-track consent")
            check(granted["analysis"] == "Off" and not granted["sample"], "sampling while paused")
            press("play")
            sample = wait(metrics, lambda v: v["analysis"] == "Levels" and v["sample"],
                          "real authorized channel level")
            check(not sample["spectrum"], "unsupported spectrum on low rate fixture")
            check(session.pause_playback(), "pause short calibration fixture")
            wait(metrics, lambda v: v["analysis"] == "Off" and not v["sample"], "stop analysis on pause")
            press("nav-course")
            view("course")
            wait(metrics, lambda v: v["translation"], "translation visible")
            session.resize(620, 590)
            view("course")
            press("read-1")
            button_bounds("segments-back")
            press("hide-translation")
            wait(metrics, lambda v: not v["translation"], "translation hidden")
            press("show-translation")
            wait(metrics, lambda v: v["translation"], "translation restored")
            press("segments-back")
            button_bounds("segment-1")
            check(metrics()["seeks"] == initial["seeks"], "reading a segment caused a seek")
            session.resize(920, 660)
            view("course")
            press("segment-1")
            landed = wait(metrics, lambda v: v["active"] == 1, "re-anchor to confirmed native position")
            check(landed["seeks"] == initial["seeks"] + 1, "segment activated more than once")
            check(abs(number(session, "time-pos") - 1.5) < 0.25, "timed text seek")
            # A provisional seek sample can be exact before mpv recomputes the
            # output delay. Observe the paused cue across a real rate change.
            for stroke, speed in (("]", 1.25), ("]", 1.5), ("backspace", 1.0)):
                key(session, stroke)
                wait(lambda: number(session, "speed"), lambda v: v and abs(v - speed) < 1e-5,
                     "paused speed change")
                until = time.monotonic() + 0.6
                while time.monotonic() < until:
                    frame = metrics()
                    check(frame["active"] == 1 and frame["seeks"] == landed["seeks"],
                          f"paused cue changed at {speed}x: {frame}")
                    time.sleep(0.05)
                check(session.get_prop("pause") == "yes", "speed change resumed playback")

            press("version")
            wait(lambda: reply(session, "state"), lambda s: "popover=Some(Variants)" in s,
                 "native version menu")
            wait(lambda: interaction(session), lambda s: s["overlay_focus"], "version menu focus")
            key(session, "end")
            key(session, "enter")
            switched = wait(metrics, lambda v: v["source"] == 0 and v["variant"] == 1 and v["rows"] == 2,
                            "confirmed alternative version")
            check(session.get_prop("pause") == "yes", "switch resumed paused playback")
            wait(lambda: number(session, "time-pos"), lambda t: t is not None and abs(t - 1.5) < 0.25,
                 "same position after version switch")
            check(switched["authorized"] == "Off", "variant inherited analysis grant")
            for page in ("album", "selection", "catalog"):
                press("back")
                view(page)
            press("add", 2)
            wait(metrics, lambda v: v["queued"] == 1 and v["source"] == 0, "queue next")
            press("nav-queue")
            view("queue")
            press("next")
            cut = wait(metrics, lambda v: v["queue"] == 0 and v["source"] == -1 and v["variant"] == 0, "queue interruption")
            check(cut["authorized"] == "Off" and not cut["sample"], "new track inherited consent")
            key(session, "pagedown")
            resumed = wait(metrics, lambda v: v["queue"] == -1 and v["source"] == 1 and v["queued"] == 0 and v["variant"] == 0,
                           "resume the interrupted source via the native shortcut")
            check(session.pause_playback(), "pause resumed item")
            wait(lambda: session.get_prop("pause"), lambda v: v == "yes", "pause before layout change")
            before = number(session, "time-pos")
            session.resize(620, 590)
            press("nav-course")
            view("course")
            press("notes")
            wait(metrics, lambda v: v["views"] == 2, "independent auxiliary transcript")
            reply(session, "workbench exit")
            wait(lambda: reply(session, "workbench"), lambda v: v.startswith("- false"), "native controls")
            check(session.get_prop("pause") == "yes" and abs(number(session, "time-pos") - before) < 0.3,
                  "leaving playback layout replaced the current stream")
            return dict(source_size=initial["size"], sample=sample["sample"], seek_count=1,
                        version=switched["variant"], paused_after_switch=True, analysis=analysis,
                        order=[initial["source"], "queue", resumed["source"]],
                        queue_size=cut["queued"], auxiliary=True, retained=True)


def unobserved_pairs(rows, left, right):
    """Only report gaps in observed effects. Which combinations are promised is a separate decision."""
    seen = [(row.get(left), row.get(right)) for row in rows]
    check(seen and all(type(v) is bool for pair in seen for v in pair), "missing observation")
    return [list(pair) for pair in product((False, True), repeat=2) if pair not in seen]


def verify_preference_outcomes(rows):
    cases = []
    for row in rows:
        check(all(type(row.get(key)) is bool for key in ("show", "resume", "privacy", "visible", "unchanged")), row)
        for key in ("opening_s", "reopened_s"):
            value = row.get(key)
            check(type(value) in (int, float) and math.isfinite(value) and value >= 0, row)
        previous = abs(row["opening_s"] - 24) < 3
        saved = abs(row["reopened_s"] - 64) < 3
        check(previous or row["opening_s"] < 3, row)
        check(saved or abs(row["reopened_s"] - 24) < 3, row)
        check(row["visible"] == row["show"], row)
        # Privacy prevents new records. Do not infer permission to write from
        # whether an earlier position could be read.
        if not row["privacy"] or not row["resume"]:
            check(previous == row["resume"], row)
        check(saved == (row["resume"] and not row["privacy"]), row)
        check(row["unchanged"] == (not saved), row)
        cases.append(dict(row, read_previous=previous, saved_new=saved))
    settings = [(c["show"], c["resume"], c["privacy"]) for c in cases]
    check(sorted(settings) == list(product((False, True), repeat=3)), "incomplete or repeated profile")
    check(not unobserved_pairs(cases, "visible", "saved_new"), "display and saving are coupled")
    return dict(cases=cases, unobserved_read_write=unobserved_pairs(cases, "read_previous", "saved_new"))


def check_preference_outcomes(binary, movie):
    """Exercise display, playback and storage together. Never parse a private media identity."""
    def launch(profile, *, show=True, resume=True, privacy=False, seek_to=None):
        settings = Path(profile.name) / "settings.conf"
        settings.write_text(
            "locale=en\nauto_update=off\nmuted=true\naudio_device=null\n"
            f"timeline_visibility={'always' if show else 'never'}\n"
            f"resume_playback={str(resume).lower()}\nprivacy_mode={str(privacy).lower()}\n",
            encoding="utf-8")
        with IrisHarnessSession(binary, profile=profile) as session:
            focus_test_window(session)
            initial = interaction(session)
            check(not initial["media_ready"] and initial["privacy"] == privacy, "unexpected startup")
            before_open = session.query_ui_json()["renders"]
            session.send(f"open {movie}")
            loaded = wait(lambda: interaction(session), lambda st: (
                st["media_ready"] and st["committed_generation"] > initial["committed_generation"]
            ), "only film in profile")
            if not privacy:
                wait(lambda: at_path(session, movie), bool, "selected test movie")
            wait(lambda: number(session, "duration"), lambda v: v == DURATION, "test movie duration")
            check(session.pause_playback(), "pause failed")
            wait(lambda: session.get_prop("pause"), lambda p: p == "yes", "initial pause")
            # A pinned dock can already be painted when pause is confirmed.
            # Requiring one more repaint of an idle player would reject it.
            dock = session.reveal_dock(after_render=before_open)["bounds"]["dock"]
            wait(lambda: session.get_prop("seeking"), lambda v: v == "no", "initial seek settled")
            opening = number(session, "time-pos")
            if seek_to is not None:
                check(reply(session, f"mpv seek {seek_to} absolute+exact").endswith(" ok"), "seek rejected")
                wait(lambda: number(session, "time-pos"), lambda v: v is not None and abs(v - seek_to) < .5,
                     "selected position")
                wait(lambda: session.get_prop("seeking"), lambda v: v == "no", "seek completed")
            state = interaction(session)
            check(state["media_ready"] and state["privacy"] == privacy and
                  state["window_id"] == loaded["window_id"] == initial["window_id"] and
                  state["committed_generation"] == loaded["committed_generation"], "window or media changed")
            check(session.get_prop("pause") == "yes", "unexpected playback during the observation")
            if seek_to is not None:
                landed = number(session, "time-pos")
                check(landed is not None and abs(landed - seek_to) < .5, "seek did not hold")
            rect = state["timeline"]
            if rect is not None:
                for axis, size in (("x", "w"), ("y", "h")):
                    check(rect[size] > 1 and dock[axis] - 1 <= rect[axis]
                          and rect[axis] + rect[size] <= dock[axis] + dock[size] + 1,
                          "timeline is outside the rendered dock")
            return opening, rect is not None

    # Seed the record through the real player. Each writer receives exactly
    # those bytes. A new process with ordinary preferences reads back the result.
    seed = tempfile.TemporaryDirectory(prefix="iris-progress-")
    with seed as root:
        launch(seed, seek_to=24)
        original = (Path(root) / "records.tsv").read_bytes()
        check(original, "no saved progress")
    rows = []
    for show, resume, privacy in product((False, True), repeat=3):
        profile = tempfile.TemporaryDirectory(prefix="iris-outcomes-")
        with profile as root:
            record = Path(root) / "records.tsv"
            record.write_bytes(original)
            opening, visible = launch(profile, show=show, resume=resume, privacy=privacy, seek_to=64)
            unchanged = record.read_bytes() == original
            reopened, control = launch(profile, show=not show)
            check(control != visible, "opposite display setting had no effect")
            rows.append(dict(show=show, resume=resume, privacy=privacy, visible=visible,
                             opening_s=opening, reopened_s=reopened, unchanged=unchanged))
    return verify_preference_outcomes(rows)


def workbench_clip(folder, movie):
    clip = Path(folder) / "clip.mp4"
    if movie:
        shutil.copyfile(movie, clip)
    else:
        make_movie(clip, "color=c=red:")
    return clip


def check_workbench_suite(binary, examples, movie, output=None):
    """Run the desktop contracts in fresh profiles. Preserve only structured observations."""
    results = {}
    with tempfile.TemporaryDirectory(prefix="iris-workbench-") as folder:
        clip = workbench_clip(folder, movie)

        def exercise(case):
            if case == "preference-outcomes":
                return check_preference_outcomes(binary, clip)
            if case == "playback-desk":
                return check_playback_desk(binary, examples)
            if case == "recovery":
                return check_startup_recovery(binary)
            elif case == "lifecycle":
                return check_plugin_lifecycle(binary, examples / "example.watch-stats.irisplugin")
            else:
                with IrisHarnessSession(binary) as session:
                    focus_test_window(session)
                    if case == "components":
                        return check_workbench_components(session, examples, clip)
                    elif case == "windows":
                        return check_workbench_windows(session, examples, clip)
                    elif case == "subtitle":
                        return check_workbench_subtitle(session, examples, clip)
                    else:
                        local = session.private_dir / clip.name
                        shutil.copyfile(clip, local)
                        session.open_and_wait(local)
                        check(session.pause_playback(), "pause failed")
                        wait(lambda: session.get_prop("pause"), lambda p: p == "yes", "initial pause")
                        if case == "playlist-drop":
                            return check_playlist_drop(session, local)
                        fixture = examples / f"example.{case}.irisplugin"
                        if case == "deep-cinema":
                            return check_workbench_video(session, fixture, local)
                        else:
                            return check_workbench_dial(session, fixture, local)

        failures = []
        cases = ("recovery", "lifecycle", "components", "amber-dial", "amber-dial-marks",
                 "deep-cinema", "subtitle", "windows", "playback-desk", "playlist-drop", "preference-outcomes")
        for case in cases:
            print(f"Checking workbench {case}", flush=True)
            try:
                results[case] = exercise(case)
            except Exception as error:
                failures.append(error)
                # Publish only case names. Diagnostic details belong in the job log.
                print(f"Workbench {case} failed: {error}", file=sys.stderr, flush=True)
        if failures:
            failed = [name for name in cases if name not in results]
            if output:
                write_report({**results, "failed": failed}, output)
            raise ExceptionGroup(f"Failed workbench cases: {failed}", failures)
    return results


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--sweep", type=int, default=0, help="Only run N oversubscribed timeline passes")
    mode.add_argument("--covers", type=int, default=0, help="Only run N full directory passes")
    mode.add_argument("--workbench-suite", type=Path, metavar="EXAMPLES", help="Run all desktop workbench contracts")
    mode.add_argument("--workbench-components", type=Path, metavar="EXAMPLES", help="Check independent workbench components and HUD")
    mode.add_argument("--workbench-subtitle", type=Path, metavar="EXAMPLES", help="Run Contract 3 multi-plugin cinema + component slot + subtitle translation E2E")
    mode.add_argument("--preference-outcomes", action="store_true", help="Check independent settings across restarts")
    parser.add_argument("--movie", type=Path, help="Use a prebuilt 100-second test video")
    mode.add_argument("--workbench-video", type=Path, metavar="PACKAGE", help="Check Deep Cinema native pixels on an unobstructed test desktop")
    mode.add_argument("--workbench-dial", type=Path, metavar="PACKAGE", help="Test the Amber Dial .irisplugin with real playback")
    mode.add_argument("--plugin-lifecycle", type=Path, metavar="WATCH_STATS", help="Test lazy activation and safe launch with 50 copies of the watch-stats example")
    mode.add_argument("--playlist-drop", action="store_true", help="Drop local files into the playlist after keyboard input")
    mode.add_argument("--inline-focus", action="store_true", help="Only test inline WebDAV field focus")
    mode.add_argument("--portrait", action="store_true")
    mode.add_argument("--catalog-navigation", type=Path, metavar="VIRTUAL_AUDIO",
                      help="Check catalog history, keyboard focus and independent player windows")
    mode.add_argument("--preset-guard", type=Path, metavar="VIRTUAL_AUDIO", help="Confirm only disclosed streaming sources")
    mode.add_argument("--update-policy", action="store_true", help="Check live updater policy using loopback")
    mode.add_argument("--shared-preferences", action="store_true", help="Check two-window settings and restart")
    mode.add_argument("--shortcut-actions", action="store_true", help="Check hold, blur and shortcut confirmation")
    mode.add_argument("--shortcut-photos", action="store_true",
                      help="Check temporary zoom, failed pictures, gallery and animated playback")
    mode.add_argument("--shortcut-scope", action="store_true", help="Check Space across video, audio and photos")
    mode.add_argument("--window-geometry", action="store_true", help="Check Enter and music cover sizing with synthetic media")
    mode.add_argument("--account-settings", action="store_true", help="Only test telemetry opt-out in Settings")
    mode.add_argument("--close-first", action="store_true", help="On macOS, close the older window first")
    parser.add_argument("--output-report", type=Path)
    args = parser.parse_args(argv)
    if args.sweep < 0 or args.covers < 0:
        parser.error("pass counts must be nonnegative")
    if args.movie and not (args.workbench_suite or args.workbench_subtitle or args.preference_outcomes):
        parser.error("--movie requires --workbench-suite, --workbench-subtitle or --preference-outcomes")
    return args


def main():
    args = parse_args()
    log = args.output_report.with_suffix(".log") if args.output_report else None
    if args.portrait:
        profile = tempfile.TemporaryDirectory(prefix="iris-window-")
        with profile as folder:
            movie = Path(folder) / "media" / "horizontal.mp4"
            movie.parent.mkdir()
            make_movie(movie, "testsrc2=")
            with IrisHarnessSession(args.bin.resolve(), profile=profile, log_path=log) as session:
                session.open_and_wait(movie)
                check(session.pause_playback(), "pause failed")
                wait(lambda: session.get_prop("pause"), lambda value: value == "yes", "initial pause")
                report = check_portrait_window(session, movie)
            with IrisHarnessSession(args.bin.resolve(), profile=profile) as session:
                report["reopened"] = wait(
                    lambda: ui["normalize_window_size"](session.query_ui_json()["window"]),
                    lambda s: s == report["restored"], "normal size after restart",
                )
        return write_report(report, args.output_report)
    if args.catalog_navigation:
        return write_report(check_catalog_navigation(
            args.bin.resolve(), args.catalog_navigation.resolve(), log), args.output_report)
    if args.preset_guard:
        return write_report(check_preset_guard(args.bin.resolve(), args.preset_guard.resolve(), log), args.output_report)
    if args.update_policy:
        return write_report(check_update_policy(args.bin.resolve(), log), args.output_report)
    if args.shared_preferences:
        return write_report(check_shared_preferences(args.bin.resolve(), log), args.output_report)
    if args.shortcut_actions:
        return write_report(check_shortcut_actions(args.bin.resolve(), log), args.output_report)
    if args.shortcut_photos:
        return write_report(check_photo_shortcuts(args.bin.resolve(), log), args.output_report)
    if args.shortcut_scope:
        return write_report(check_shortcut_scope(args.bin.resolve(), log), args.output_report)
    if args.window_geometry:
        return write_report(check_window_geometry(args.bin.resolve(), log), args.output_report)
    if args.account_settings:
        return write_report(check_account_settings(args.bin.resolve(), log), args.output_report)
    if args.preference_outcomes:
        with tempfile.TemporaryDirectory(prefix="iris-preferences-") as folder:
            result = check_preference_outcomes(args.bin.resolve(), workbench_clip(folder, args.movie))
            return write_report(result, args.output_report)
    if args.workbench_suite:
        report = check_workbench_suite(args.bin.resolve(), args.workbench_suite.resolve(), args.movie,
                                       args.output_report)
        return write_report(report, args.output_report)
    if args.workbench_components:
        with tempfile.TemporaryDirectory(prefix="iris-components-") as folder:
            clip = workbench_clip(folder, None)
            with IrisHarnessSession(args.bin.resolve()) as session:
                focus_test_window(session)
                report = check_workbench_components(session, args.workbench_components.resolve(), clip)
                close_last_window(session, "workbench/components")
        return write_report(report, args.output_report)
    if args.workbench_subtitle:
        with tempfile.TemporaryDirectory(prefix="iris-workbench-subtitle-") as folder:
            clip = workbench_clip(folder, args.movie)
            with IrisHarnessSession(args.bin.resolve(), log_path=log) as session:
                report = check_workbench_subtitle(session, args.workbench_subtitle.resolve(), clip)
                close_last_window(session, "workbench/subtitle")
        return write_report(report, args.output_report)
    if args.plugin_lifecycle:
        return write_report(check_plugin_lifecycle(args.bin.resolve(), args.plugin_lifecycle), args.output_report)
    if args.inline_focus:
        profile = tempfile.TemporaryDirectory(prefix="iris-inline-focus-")
        with profile as folder:
            (Path(folder) / "settings.conf").write_text(
                "locale=zh-CN\nui_size=standard\nauto_update=off\n", encoding="utf-8")
            with IrisHarnessSession(args.bin.resolve(), profile=profile, log_path=log) as session:
                report = {}
                if sys.platform == "darwin":
                    report["surviving_window"] = check_rapid_window_turnover(session)
                report["inline_focus"] = check_inline_focus(session)
                close_last_window(session, "inline-focus", timeout=8,
                                  shortcut="cmd-w" if sys.platform == "darwin" else None)
                report["last_window_exit"] = True
            with IrisHarnessSession(args.bin.resolve(), profile=profile, log_path=log) as session:
                report["detached_form"] = check_detached_form(session)
                close_last_window(session, "detached-form")
        return write_report(report, args.output_report)

    with IrisHarnessSession(args.bin.resolve(), log_path=log) as session:
        folder = session.private_dir / "media"
        folder.mkdir()
        movie = folder / "clip-000.mp4"
        source = "color=c=red:" if args.workbench_video else "testsrc2="
        make_movie(movie, source)
        if args.covers:
            for i in range(1, COVERS):
                os.link(movie, folder / f"clip-{i:03}.mp4")
        if not (args.sweep or args.covers or args.workbench_dial or args.workbench_video or args.playlist_drop):
            pending_fit = check_frameless_during_load(session, movie)
        session.open_and_wait(movie)
        check(session.pause_playback(), "pause failed")
        wait(lambda: session.get_prop("pause"), lambda value: value == "yes", "initial pause")
        if args.playlist_drop:
            return write_report(check_playlist_drop(session, movie), args.output_report)
        if args.workbench_video:
            return write_report(check_workbench_video(session, args.workbench_video, movie), args.output_report)
        if args.workbench_dial:
            return write_report(check_workbench_dial(session, args.workbench_dial, movie), args.output_report)
        show_test_window(session)
        session.resize(1200, 660)
        if args.sweep:
            report = {"timeline": sweep(session, args.sweep)}
        elif args.covers:
            report = {"directory": sweep_covers(session, movie, args.covers)}
        else:
            report = {
                "focus": check_focus(session),
                "search_focus": check_search_focus(session),
                "frameless_during_load": pending_fit,
                "frameless": check_frameless(session),
                "toolbar": check_toolbar(session),
                "privacy": check_privacy(session, movie, args.close_first),
            }
    write_report(report, args.output_report)


def write_report(report, path):
    text = json.dumps(report, ensure_ascii=False, indent=2)
    if path:
        path.write_text(text + "\n", encoding="utf-8")
    print(text)


if __name__ == "__main__":
    main()
