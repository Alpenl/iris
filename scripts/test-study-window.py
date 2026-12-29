#!/usr/bin/env python3
"""Exercise the built-in notebook with generated media and a loopback speech server."""
import argparse
import json
import runpy
import subprocess
import tempfile
import threading
import time
from http.server import HTTPServer
from pathlib import Path

driver = runpy.run_path(str(Path(__file__).with_name("test-window-interactions.py")))
wait, reply = driver["wait"], driver["reply"]


def exercise(s, movie, received, output):
    def state():
        return json.loads(reply(s, "panel-state"))

    def doc():
        return next((d for d in state()["docs"] if d["mount"]), {})

    def click(x, y):
        assert "failed" not in reply(s, f"click {x} {y}")
        time.sleep(0.25)

    def snap(name):
        if output:
            s.move_mouse(1120, 540)
            time.sleep(0.25)
            assert s.snap(output / (name + ".png"))

    def open_note():
        s.send("notes-open")
        s.wait_for("[iris/control] panel-state ")
        return wait(doc, lambda d: d.get("revision", 0) and d["bounds"][2], "notebook editor")

    driver["focus_test_window"](s)
    s.open_and_wait(movie)
    assert s.pause_playback()
    s.resize(1160, 740)
    time.sleep(0.5)
    first = open_note()
    assert first["bytes"] == 0
    click(first["bounds"][0] + 18, first["bounds"][1] + 18)
    mod = driver["MOD"]

    def keys(*strokes):
        for stroke in strokes:
            driver["key"](s, stroke)

    keys(*(["enter"] * 36))
    long_note = wait(doc, lambda d: d["bytes"] == 36 and d["painted"] == d["revision"] and d["scroll"] > 0, "scroll to caret")
    start = time.perf_counter()
    keys(*("abcdefghij"))
    typed = wait(doc, lambda d: d["bytes"] == 46 and d["painted"] == d["revision"], "type")
    assert typed["layouts"] > long_note["layouts"]
    print("10 keys through driver, ms", round((time.perf_counter() - start) * 1000, 1))
    x, y = first["bounds"][:2]
    start = time.perf_counter()
    assert reply(s, f"wheel {x+25} {y+35} 4") == "ok"
    moved = wait(doc, lambda d: d["scroll"] < typed["scroll"] and d["paints"] > typed["paints"], "scroll up")
    print("Wheel through driver, ms", round((time.perf_counter() - start) * 1000, 1),
          "extra layouts", moved["layouts"] - typed["layouts"])
    assert moved["layouts"] == typed["layouts"]
    keys(mod + "-a", "backspace")
    keys("a", "b", "a", mod + "-f", "a", "enter")
    wait(doc, lambda d: d["bounds"][1] > first["bounds"][1], "find text")
    click(881, first["bounds"][1]+43)
    keys("q", "w")
    click(1117, first["bounds"][1]+43)
    wait(doc, lambda d: d["bytes"] == 5, "replace all")
    keys("escape", mod + "-z")
    wait(doc, lambda d: d["bytes"] == 3, "undo replace all")
    keys(mod + "-a", "backspace")
    keys("/", "down", "down")
    wait(doc, lambda d: d["bounds"][1] > first["bounds"][1], "slash menu")
    snap("format")
    keys("enter")
    wait(doc, lambda d: d["bytes"] == 6, "task from slash menu")
    keys("t", "a", "s", "k")
    task = wait(doc, lambda d: d["bytes"] == 10, "task content")
    click(task["bounds"][0] + 5, task["bounds"][1] + 8)
    wait(doc, lambda d: d["revision"] == task["revision"] + 1, "toggle checkbox")
    keys("tab")
    wait(doc, lambda d: d["bytes"] == 12, "indent task")
    keys("shift-tab")
    wait(doc, lambda d: d["bytes"] == 10, "outdent task")
    keys(mod + "-a", "a", mod + "-a", mod + "-b")
    wait(doc, lambda d: d["bytes"] == 5, "bold selection")
    keys(mod + "-z")
    wait(doc, lambda d: d["bytes"] == 1, "undo bold")
    keys(mod + "-a", "backspace", "1", ".", "space", "a", "enter")
    wait(doc, lambda d: d["bytes"] == 8, "continue numbered list")
    keys("enter")
    wait(doc, lambda d: d["bytes"] == 5, "exit empty item")
    keys(mod + "-a", "backspace")
    wait(doc, lambda d: d["bytes"] == 0, "reset note")

    # The narrow preview keeps both search fields but unmounts the editor.
    # Check painted focus bounds so a stale field key cannot pass this test.
    def focused_form():
        return driver["interaction"](s)["focused_form"]

    keys(mod + "-f")
    find = wait(focused_form, lambda r: r and r["h"] < 60, "find field")
    click(989, 54)
    wait(doc, lambda d: d["preview"], "preview with search bar")
    driver["click"](s, find)
    wait(focused_form, lambda r: r == find, "focus find in preview")
    keys("shift-tab")
    wait(focused_form, lambda r: r and r["y"] >= find["y"] + find["h"], "wrap to replace")
    keys("tab")
    wait(focused_form, lambda r: r == find, "wrap to find")
    keys("escape")
    wait(lambda: driver["interaction"](s), lambda u: u["viewport_focus"], "leave search in preview")
    click(989, 54)
    wait(doc, lambda d: not d["preview"] and d["bounds"][1] == first["bounds"][1], "return to editor")
    before = float(s.get_prop("time-pos"))
    click(1046, 722)
    wait(doc, lambda d: d["more"], "show frame navigation")
    click(966, 694)
    wait(lambda: float(s.get_prop("time-pos")), lambda x: x > before, "step forward")
    click(924, 694)
    wait(lambda: float(s.get_prop("time-pos")), lambda x: abs(x - before) < .025, "step back")
    click(1046, 722)
    wait(doc, lambda d: not d["more"], "hide frame navigation")
    click(996, 722)
    frame = wait(doc, lambda d: d["bytes"] > 150, "frame and anchor")
    photos = list(s.private_dir.rglob("*.jpg"))
    assert any(p.read_bytes().startswith(b"\xff\xd8") and len(p.stem) == 64 for p in photos)
    click(1021, 722)
    cue = wait(doc, lambda d: d["bytes"] > frame["bytes"] + 100, "subtitle quotation")
    assert 105 < cue["bounds"][1] < 125 and cue["bounds"][1]+cue["bounds"][3] >= 690 and not cue["toolbar"][2], cue
    snap("editor")
    s.send("mpv seek 5 absolute+exact")
    wait(lambda: float(s.get_prop("time-pos")), lambda x: x >= 4.9, "prepare frame click")
    click(941, cue["bounds"][1] + 130)
    image = wait(doc, lambda d: d["scale"] == 100 and d["toolbar"][2] and d["image"][2], "selected image toolbar")
    assert image["bounds"] == cue["bounds"] and float(s.get_prop("time-pos")) >= 4.9
    snap("image-selection")
    def image_button(index):
        x, y, w, h = wait(doc, lambda d: d["toolbar"][2] and d["image"][2]
                          and d["painted"] == d["revision"], "image commands")["toolbar"]
        click(x + 22 + 36*(index % 8), y + 16 + 24*(index // 8))

    def pull(start, end):
        for phase, point in [("start", start), ("move", end), ("end", end)]:
            assert reply(s, f"drag-{phase} {point[0]} {point[1]}") == "ok"

    # A caption field exists only while its bar is open. Leaving it via
    # preview must not add its old draft to the editor's Tab order.
    image_button(10)
    wait(focused_form, lambda r: r and r["h"] < 60, "caption field")
    keys("x")
    click(989, 54)
    wait(doc, lambda d: d["preview"], "preview while editing caption")
    click(989, 54)
    wait(doc, lambda d: not d["preview"], "leave caption preview")
    x, y, w, h = image["image"]
    click(x + w / 2, y + h / 2)
    wait(doc, lambda d: d["scale"] == 100 and d["toolbar"][2], "reselect after preview")
    keys("tab")
    wait(focused_form, lambda r: r and r["h"] > 60, "Tab skips dismissed caption")
    assert doc()["revision"] == image["revision"]

    original = {p: p.read_bytes() for p in photos}
    image_button(2)
    half = wait(doc, lambda d: d["scale"] == 50 and 140 < d["image"][2] < 160, "resize image")
    assert half["bytes"] > cue["bytes"] and half["bounds"] == cue["bounds"]
    snap("image-half")
    image_button(13)
    aligned = wait(doc, lambda d: d["image"][0] > half["image"][0] + 50, "align right")
    x, y, w, h = aligned["image"]
    pull((x, y+h), (x-49, y+h+28))
    dragged = wait(doc, lambda d: 60 < d["scale"] < 74 and d["image"][2] > w+35, "corner drag")
    assert dragged["revision"] == aligned["revision"] + 1
    snap("image-drag")
    keys(mod+"-z")
    wait(doc, lambda d: d["scale"] == 50 and d["image"][2] == w, "single undo for drag")
    image_button(8)
    editing = wait(doc, lambda d: d["cropping"] and d["toolbar"][2] < 150, "crop editor")
    x,y,w,h = editing["image"]
    pull((x,y), (x+w*0.3,y+h*0.12))
    snap("image-crop")
    assert doc()["revision"] == editing["revision"]
    image_button(0)
    clipped = wait(doc, lambda d: not d["cropping"] and d["revision"] == editing["revision"]+1, "crop commit")
    image_button(10)
    keys("p", "i", "c", "enter")
    captioned = wait(doc, lambda d: d["bytes"] != clipped["bytes"] and d["scale"] == 50, "caption")
    snap("image-caption")
    image_button(9)
    wait(doc, lambda d: d["scale"] == 100 and d["bytes"] < captioned["bytes"], "reset presentation")
    keys(mod+"-z")
    wait(doc, lambda d: d["scale"] == 50 and d["bytes"] == captioned["bytes"], "undo reset")
    for _ in range(4):
        keys(mod+"-z")
    wait(doc, lambda d: d["bytes"] == cue["bytes"] and d["scale"] == 100
         and d["painted"] == d["revision"] and d["toolbar"] == image["toolbar"], "undo image changes")
    assert all(p.read_bytes() == contents for p, contents in original.items())
    image_button(0)
    wait(lambda: float(s.get_prop("time-pos")), lambda x: abs(x - before) < .05,
         "inline frame jump")
    s.send("mpv seek 6 absolute+exact")
    wait(lambda: float(s.get_prop("time-pos")), lambda x: x >= 5.9, "prepare inline jump")
    click(888, cue["bounds"][1] + 10)
    wait(lambda: float(s.get_prop("time-pos")), lambda x: abs(x - before) < .05,
         "inline timestamp jump")
    wait(doc,lambda d: not d["toolbar"][2],"timestamp clears image selection")
    for phase, x in [("start",854),("move",944),("end",944)]:
        assert reply(s, f"drag-{phase} {x} {cue['bounds'][1]+241}") == "ok"
        if phase=="move":
            wait(doc, lambda d: not d["toolbar"][2], "hide tools during drag")
    selected = wait(doc, lambda d: d["toolbar"][2] and not d["scale"], "floating text tools")
    assert selected["bounds"] == cue["bounds"]
    snap("toolbar")
    x, y, w, h = selected["toolbar"]
    click(x + 20, y + h/2)
    wait(doc, lambda d: d["bytes"] == cue["bytes"] + 4, "bold via toolbar")
    keys(mod + "-z", "escape")
    wait(doc, lambda d: d["bytes"] == cue["bytes"] and not d["toolbar"][2], "undo and dismiss")
    click(959, 54)
    wait(doc, lambda d: d["bounds"][1] > cue["bounds"][1], "view options")
    click(848, cue["bounds"][1]+6)
    raw = wait(doc, lambda d: d["source"], "show raw Markdown")
    assert raw["bytes"] == cue["bytes"] and not raw["toolbar"][2]
    snap("source")
    click(848, cue["bounds"][1]+6)
    wait(doc, lambda d: not d["source"], "compact notebook references")
    click(959, 54)
    wait(doc, lambda d: d["bounds"][1] == cue["bounds"][1], "collapse options")
    click(989, 54)
    wait(doc, lambda d: d["preview"], "Markdown")
    snap("preview")
    s.send("mpv seek 6 absolute+exact")
    wait(lambda: float(s.get_prop("time-pos")), lambda x: x >= 5.9, "prepare jump")
    # GPUI InteractiveText installs its release handler on the next paint.
    for phase in ("start", "end"):
        assert reply(s, f"drag-{phase} 866 {cue['bounds'][1]+11}") == "ok"
        time.sleep(0.2)
    wait(lambda: float(s.get_prop("time-pos")), lambda x: abs(x - before) < .05, "time link")
    click(989, 54)
    click(990, 88)
    wait(doc, lambda d: d["tab"] == "Transcript", "transcript tab")
    click(954, 722)
    consent = wait(doc, lambda d: d["consent"], "audio consent")
    snap("consent")
    click(956, 722)
    assert not doc()["consent"] and not received
    click(954, 722)
    consent = wait(doc, lambda d: d["consent"], "second consent")
    assert not received
    click(1008, 722)
    result = wait(doc, lambda d: d["lines"] == 1, "transcription", timeout=20)
    assert len(received) == 1 and result["bytes"] == cue["bytes"]
    snap("transcript")
    click(1103, 160)
    wait(doc, lambda d: d["tab"] == "Body", "return to editor after inserting transcript")
    edited = wait(doc, lambda d: d["bytes"] > cue["bytes"] + 95, "insert transcript")
    click(968, cue["bounds"][1]+104)
    wait(doc,lambda d: d["scale"] == 100 and d["image"][2], "reselect frame")
    image_button(2)
    wait(doc,lambda d: d["scale"] == 50 and d["image"][2] < 160 and d["toolbar"][1] < 250, "half width")
    image_button(11)
    wait(doc,lambda d: d["image"][0] < 850, "left alignment")
    image_button(8)
    box = wait(doc,lambda d: d["cropping"] and d["toolbar"][2] < 150, "second crop")
    x,y,w,h = box["image"]
    pull((x+w, y+h), (x+w*0.7, y+h*0.92))
    keys("escape")
    wait(doc,lambda d: not d["cropping"] and d["toolbar"][2] > 250, "cancel crop")
    assert doc()["revision"] == box["revision"]
    image_button(8)
    wait(doc,lambda d: d["cropping"] and d["toolbar"][2] < 150, "crop again")
    pull((x+w, y+h), (x+w*0.7, y+h*0.92))
    keys("enter")
    clipped = wait(doc,lambda d: not d["cropping"] and d["image"][3] > h+12
                   and d["toolbar"][2] > 250, "commit with enter")
    image_button(10)
    keys("f","r","a","m","e","enter")
    edited = wait(doc,lambda d: d["revision"] == clipped["revision"]+1 and d["image"][2], "caption saved")
    keys(mod + "-s")
    wait(doc, lambda d: d["accepted"] == edited["revision"], "save notebook")
    click(1141, 54)
    wait(state, lambda a: not a["panels"], "close notebook")
    restored = open_note()
    assert restored["session"] != first["session"] and restored["bytes"] == edited["bytes"]
    click(900, restored["bounds"][1]+99)
    restored_frame = wait(doc,lambda d: d["scale"] == 50 and d["image"][3] > h+12, "restored crop")
    assert restored_frame["image"] == edited["image"] and restored_frame["image"][0] < 850
    assert all(p.read_bytes() == contents for p, contents in original.items())
    keys("escape")
    snap("restored")
    click(989, 54)
    wait(doc, lambda d: d["preview"], "reopen preview")
    snap("saved")
    click(989, 54)
    click(1095, 88)
    wait(doc, lambda d: d["tab"] == "History" and d["history"] == 1, "saved notes")
    click(939, 162)
    wait(doc, lambda d: d["tab"] == "Body", "reopen from history")
    click(990, 88)
    wait(doc, lambda d: d["tab"] == "Transcript", "saved excerpts")
    click(1022, 722)
    consent = wait(doc, lambda d: d["consent"], "follow consent")
    click(1008, 722)
    assert doc()["working"] and len(received) == 1
    s.send("mpv set speed 3")
    s.send("mpv set pause no")
    wait(doc, lambda d: d["lines"] >= 1, "follow transcript", timeout=15)
    s.send("mpv set pause yes")
    s.send("mpv seek 1 absolute+exact")
    wait(doc, lambda d: not d["working"], "seek cancels transcription")
    assert doc()["bytes"] == restored["bytes"]
    print("PASS resize drag, alignment, crop/cancel/reset, caption, reopened crop, unchanged JPEG, floating selection, image scaling, dismissed caption focus, find/replace, slash, tasks, indent, bold, undo, lists, inline frame and time links, shortcut save, frame stepping, JPEG, subtitle, Markdown jump, consent, audio, "
          "manual insertion, save/reopen, follow and seek cancellation")


def exercise_reader(s, movie):
    """Filtering and browsing timed notes must never seek without a row click."""
    root = s.private_dir / "notes"
    root.mkdir(exist_ok=True)
    count = 1100  # More than the Markdown preview can mount at once.
    source = "".join(
        f"[{i}](#t={i*1000}) {'Match' if i in (3, 12) else 'Other'} {i}{' K' if i >= 2 else ''}\n\n"
        for i in range(count)
    ).encode("utf-8")
    (root / "notes.md").write_bytes(source)

    def doc():
        return json.loads(reply(s, "panel-state"))["docs"][0]

    def click(x, y):
        assert "failed" not in reply(s, f"click {x} {y}")
        time.sleep(0.2)

    driver["focus_test_window"](s)
    s.open_and_wait(movie)
    assert s.pause_playback()
    s.resize(1160, 740)
    s.send("notes-open")
    s.wait_for("[iris/control] panel-state ")
    wait(doc, lambda d: d["bounds"][2], "reader ready")
    click(990, 88)
    wait(doc, lambda d: d["hits"] == count, "time-linked notes")
    assert reply(s, "wheel 970 320 -4") == "ok"
    wait(doc, lambda d: d["manual"], "manual scroll suspends follow")
    click(1118, 126)
    wait(doc, lambda d: not d["manual"], "resume tracking")
    before = float(s.get_prop("time-pos"))
    click(875, 126)
    for letter in "match":
        driver["key"](s, letter)
    wait(doc, lambda d: d["hits"] == 2, "case insensitive search")
    click(1125, 126)
    assert abs(float(s.get_prop("time-pos")) - before) < 0.05
    click(933, 171)
    wait(lambda: float(s.get_prop("time-pos")), lambda pos: abs(pos - 3) < 0.1, "click result to seek")
    click(875, 126)
    driver["key"](s, driver["MOD"] + "-a")
    for stroke, hits in [("k", count - 2), ("z", 0), ("backspace", count - 2)]:
        driver["key"](s, stroke)
        wait(doc, lambda d: d["hits"] == hits, f"folded search after {stroke}")
    assert abs(float(s.get_prop("time-pos")) - 3) < 0.1
    click(933, 171)
    wait(lambda: float(s.get_prop("time-pos")), lambda pos: abs(pos - 2) < 0.1, "first restored match")
    click(882, 88)
    wait(doc, lambda d: d["tab"] == "Body" and d["bytes"] == len(source), "unchanged note")
    assert (root / "notes.md").read_bytes() == source
    print("PASS transcript search, manual scroll, follow and click-to-seek")


def exercise_media_notes(s, movie):
    """Keep each media document separate, including unsaved text after switching."""
    def docs():
        return json.loads(reply(s, "panel-state"))["docs"]

    def open_media(path, count):
        if path.suffix == ".m4a":
            s.send(f"open {path}")
            wait(lambda: s.get_prop("path") or "", lambda value: value.endswith(path.name), "audio")
        else:
            s.open_and_wait(path)
        assert s.pause_playback()
        s.send("notes-open media")
        s.wait_for("[iris/control] panel-state ")
        return wait(docs, lambda items: len(items) == count and items[-1]["bounds"][2], "media note")

    driver["focus_test_window"](s)
    s.resize(1160, 740)
    first = open_media(movie, 1)[0]
    x, y = first["bounds"][:2]
    assert "failed" not in reply(s, f"click {x+15} {y+12}")
    driver["key"](s, "a")
    wait(docs, lambda items: items[0]["bytes"] == 1, "movie draft")
    previous, current = open_media(movie.with_suffix(".m4a"), 2)
    assert previous["bytes"] == 1 and current["bytes"] == 0
    assert previous["session"] != current["session"]
    open_media(movie, 2)
    again = wait(docs, lambda items: items[0]["paints"] > previous["paints"], "movie note painted")[0]
    assert again["session"] == first["session"] and again["bytes"] == 1
    x, y = again["bounds"][:2]
    assert "failed" not in reply(s, f"click {x+15} {y+12}")
    wait(docs, lambda items: items[0]["focused"], "movie note focus")
    driver["key"](s, driver["MOD"] + "-s")
    wait(docs, lambda items: items[0]["accepted"] == items[0]["revision"], "save media note")
    path, = s.private_dir.rglob("notes/*.md")
    assert path.read_text(encoding="utf-8") == "a"
    accepted = docs()[0]["accepted"]
    path.write_text("external edit", encoding="utf-8")
    driver["key"](s, "end")
    driver["key"](s, "b")
    draft = wait(docs, lambda items: items[0]["bytes"] == 2, "second revision")[0]
    driver["key"](s, driver["MOD"] + "-s")
    failed = wait(docs, lambda items: items[0]["failed"], "external edit detected")[0]
    assert failed["accepted"] == accepted and failed["revision"] == draft["revision"]
    assert path.read_text(encoding="utf-8") == "external edit"
    # Resolve the disk conflict without touching the pending draft.
    path.write_text("a", encoding="utf-8")
    driver["key"](s, driver["MOD"] + "-s")
    wait(docs, lambda items: not items[0]["failed"] and items[0]["accepted"] == draft["revision"],
         "retry same revision")
    assert path.read_text(encoding="utf-8") == "ab"
    assert s.get_prop("pause") == "yes", "document input reached the player"
    print("PASS media note isolation, draft retention, external change detection and save retry")


def exercise_page(s, movie, output):
    """Expand the notebook over the whole window with no media, audio and video."""
    def state():
        return json.loads(reply(s, "panel-state"))

    def page(want, label):
        return wait(lambda: state()["page"],
                    lambda p: all(p[k] == v for k, v in want.items()), label)

    def note_width(low, high, label):
        return wait(lambda: next((d for d in state()["docs"] if d["mount"]), {}),
                    lambda d: d.get("revision", 0) and low < d["bounds"][2] < high, label)

    def act(action):
        s.send("panel-page " + action)

    def click(x, y):
        assert "failed" not in reply(s, f"click {x} {y}")
        time.sleep(0.25)

    def snap(name):
        if output:
            time.sleep(0.25)
            assert s.snap(output / (name + ".png"))

    def key(stroke):
        driver["key"](s, stroke)

    def drawn(want):
        wait(lambda: s.get_prop("sub-visibility"), lambda v: v == want, "subtitle in picture " + want)

    driver["focus_test_window"](s)
    s.resize(1280, 800)
    s.send("notes-open")
    s.wait_for("[iris/control] panel-state ")
    note_width(600, 700, "page without media")
    opened = page({"sidebar": True, "media": False, "picture": False}, "notebook without media")
    assert opened["open"]

    def sidebar():
        button = wait(lambda: s.query_ui_json()["bounds"]["sidebar_toggle"], bool, "sidebar button")
        driver["click"](s, button)

    sidebar()
    page({"sidebar": False, "media": False}, "hide notes independently of an empty player")
    sidebar()
    page({"sidebar": True}, "show notes again")
    snap("page-empty")

    s.open_and_wait(movie)
    assert s.pause_playback()
    page({"sidebar": True, "picture": True, "caption": True}, "notebook beside the picture")
    drawn("no")
    snap("page-video")
    sidebar()
    page({"sidebar": False, "picture": True, "caption": True}, "independent notes sidebar")
    drawn("no")
    sidebar()
    page({"sidebar": True, "picture": True}, "show notes again")
    act("picture")
    page({"sidebar": True, "picture": False, "caption": False}, "hide the picture and caption")
    drawn("yes")
    before = float(s.get_prop("time-pos"))
    key("right")
    wait(lambda: float(s.get_prop("time-pos")), lambda x: x > before + 3, "shortcuts without a picture")
    act("picture")
    page({"picture": True}, "show the picture")
    key("v")
    page({"caption": False}, "the user hides subtitles")
    drawn("no")
    key("v")
    page({"caption": True}, "the user shows subtitles")
    drawn("no")
    key("i")
    info = wait(lambda: s.query_ui_json()["bounds"]["info"], lambda b: b and b["h"] > 200, "details card")
    assert 0 <= info["x"] < 300 and info["x"] + info["w"] <= 1020 and info["y"] + info["h"] < 760
    snap("page-info")
    key("i")
    key("f")
    page({"open": 0}, "fullscreen shows the picture alone")
    drawn("yes")
    time.sleep(1)
    key("f")
    page({"picture": True, "caption": True}, "return from fullscreen")
    drawn("no")
    time.sleep(1)
    s.resize(640, 740)
    page({"sidebar": False, "picture": True}, "narrow window")
    snap("page-narrow")
    s.resize(1280, 800)

    sound = movie.with_suffix(".m4a")
    s.send(f"open {sound}")
    wait(lambda: s.get_prop("path") or "", lambda p: p.endswith(sound.name), "audio")
    page({"sidebar": True, "media": True, "picture": False}, "audio has no picture area")
    snap("page-audio")
    s.send("sidebar playlist")
    page({"open": 0}, "asking for the playlist returns the note to the side")
    note_width(200, 400, "note beside the player")
    drawn("yes")
    print("PASS notebook page: no media, picture column, subtitle text, shortcuts, details, fullscreen, "
          "narrow window, audio, back to the side")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, default=Path("target/debug/iris"))
    parser.add_argument("--output", type=Path)
    parser.add_argument("--page-only", action="store_true",
                        help="Check the expanded notebook and skip the editor")
    parser.add_argument("--recognize", action="store_true",
                        help="Use macOS say and a local PocketSphinx decoder on synthetic speech")
    args = parser.parse_args()
    received = []
    service = runpy.run_path(str(Path(__file__).with_name("study-local-asr.py")))
    decoder = service["local_recognizer"]() if args.recognize else None

    def recognize(pcm):
        assert any(pcm)
        received.append(len(pcm))
        if decoder:
            result = decoder(pcm)
            print("Local recognition", result["text"])
            assert result["text"].strip()
            return result
        return {"text": "语音转写样例", "summary": "课堂小结"}

    with tempfile.TemporaryDirectory() as tmp, HTTPServer(("127.0.0.1", 8178), service["handler"](recognize)) as server:
        movie = Path(tmp) / "demo.mp4"
        audio = ["-f", "lavfi", "-i", "sine=frequency=440:duration=32"]
        if args.recognize:
            voice = movie.with_suffix(".aiff")
            subprocess.run(["say", "-v", "Samantha", "-o", str(voice),
                            "One two three. Today we are learning about the history of music."], check=True)
            audio = ["-stream_loop", "-1", "-i", str(voice)]
        subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i",
                        "testsrc2=size=480x270:rate=24", *audio, "-t", "32", "-c:v", "libx264",
                        "-preset", "ultrafast", "-c:a", "aac", str(movie)], check=True)
        subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i",
                        "sine=frequency=440:duration=32", "-c:a", "aac",
                        str(movie.with_suffix(".m4a"))], check=True)
        movie.with_suffix(".srt").write_text("1\n00:00:00,000 --> 00:00:32,000\nDemo cue 字幕\n\n", encoding="utf-8")
        worker = threading.Thread(target=server.serve_forever)
        worker.start()
        try:
            with driver["IrisHarnessSession"](args.bin.resolve()) as session:
                exercise_page(session, movie, args.output)
            if args.page_only:
                return
            with driver["IrisHarnessSession"](args.bin.resolve()) as session:
                exercise(session, movie, received, args.output)
            with driver["IrisHarnessSession"](args.bin.resolve()) as session:
                exercise_media_notes(session, movie)
            with driver["IrisHarnessSession"](args.bin.resolve()) as session:
                exercise_reader(session, movie)
        finally:
            server.shutdown()
            worker.join()


if __name__ == "__main__":
    main()
