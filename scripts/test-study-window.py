#!/usr/bin/env python3
"""Exercise the built-in notebook with generated media and a loopback speech server."""
import argparse
import json
import re
import runpy
import subprocess
import tempfile
import threading
import time
from http.server import HTTPServer
from pathlib import Path

driver = runpy.run_path(str(Path(__file__).with_name("test-window-interactions.py")))
wait, reply = driver["wait"], driver["reply"]


def bottom(rect):
    _, y, _, height = rect
    return y + height


class Notebook:
    """Drive only the foreground document, using its current painted controls."""

    def __init__(self, session, output=None):
        self.s = session
        self.output = output

    def state(self):
        return json.loads(reply(self.s, "panel-state"))

    def doc(self):
        state = self.state()
        # Switched-away drafts retain their session and last editor bounds.
        mounted = {p["id"] for p in state["panels"]}
        return next((d for d in state["docs"] if d["mount"] in mounted), None)

    def until(self, predicate, label, timeout=6):
        return wait(self.doc, lambda d: d and predicate(d), label, timeout=timeout)

    def open(self, *, media=False):
        self.s.send("notes-open media" if media else "notes-open")
        self.s.wait_for("[iris/control] panel-state ")
        return self.until(lambda d: d["revision"] and d["painted"] == d["revision"]
                          and d["bounds"][2] and "more" in d["controls"], "notebook editor")

    def keys(self, *strokes):
        for stroke in strokes:
            driver["key"](self.s, stroke)

    def bounds(self, name):
        return self.until(lambda d: name in d["controls"], f"paint {name}")["controls"][name]

    def point(self, x, y):
        assert "failed" not in reply(self.s, f"click {x} {y}"), (x, y)

    def click(self, name):
        x, y, w, h = self.bounds(name)
        self.point(x + w / 2, y + h / 2)

    def focus(self):
        x, y, w, h = self.doc()["bounds"]
        # Below the short fixture's final line, away from links and frame handles.
        self.point(x + w / 2, y + h - 4)
        self.until(lambda d: d["focused"] and d["painted"] == d["revision"], "focus editor")
        wait(self.focused_form, lambda r: r and r["h"] > 60, "paint editor focus")

    def focused_form(self):
        return driver["interaction"](self.s)["focused_form"]

    def drag(self, phase, point):
        assert reply(self.s, f"drag-{phase} {point[0]} {point[1]}") == "ok"

    def pull(self, start, end):
        self.drag("start", start)
        self.drag("move", end)
        self.drag("end", end)

    def snap(self, name):
        if self.output:
            assert self.s.snap(self.output / (name + ".png"))

    def more(self, item):
        self.click("more")
        self.until(lambda d: d["menu"] == "More" and item in d["controls"], f"More > {item}")
        self.click(item)

    def dismiss_more(self):
        self.click("more")
        self.until(lambda d: not d["menu"] and "expand" not in d["controls"], "dismiss More")

    def preview(self):
        self.more("preview")
        d = self.until(lambda d: d["preview"] and "edit" in d["controls"], "preview")
        assert not d["searching"] and not d["focused"]
        assert not {"Body", "Transcript", "query", "replacement", "time", "format",
                    "text-0", "half"} & d["controls"].keys(), d
        wait(lambda: driver["interaction"](self.s), lambda u: u["viewport_focus"]
             and not u["focused_form"], "preview releases form focus")

    def edit(self):
        self.click("edit")
        return self.until(lambda d: not d["preview"] and d["focused"] and "edit" not in d["controls"]
                          and d["painted"] == d["revision"], "back to editor")

    def image(self, scale, label):
        return self.until(lambda d: d["scale"] == scale and d["painted"] == d["revision"]
                          and d["image"][2] and "half" in d["controls"] and not d["cropping"], label)

    def select_image(self, scale):
        d = self.until(lambda d: d["painted"] == d["revision"] and all(d["frame_hit"]),
                       "painted frame hit inside editor")
        self.point(*d["frame_hit"])
        return self.image(scale, "select frame")

    def image_action(self, action):
        self.click("image-more")
        menu = self.until(lambda d: d["menu"] == "Image" and "image-replay" in d["controls"],
                          "image actions")
        assert {"image-" + k for k in ("replay", "image", "copy", "reveal", "path",
                                       "reset", "remove")} <= menu["controls"].keys()
        self.click("image-" + action)
        self.until(lambda d: not d["menu"] and "image-replay" not in d["controls"], "close image menu")

    def caption(self):
        self.click("caption")
        self.until(lambda d: d["caption"] and "half" not in d["controls"], "inline caption")
        return wait(self.focused_form, lambda r: r and r["h"] < 60, "caption field")

    def crop(self):
        self.click("crop")
        return self.until(lambda d: d["cropping"] and d["image"][2] and "crop-apply" in d["controls"]
                          and "half" not in d["controls"], "crop footer")

    def save(self, revision):
        self.until(lambda d: d["accepted"] == d["revision"] == revision and not d["failed"],
                   f"persist revision {revision}")


def exercise(s, movie, received, output):
    note = Notebook(s, output)
    doc, until, click, keys, snap = note.doc, note.until, note.click, note.keys, note.snap
    mod = driver["MOD"]
    path = s.private_dir / "notes" / "notes.md"

    def position():
        return float(s.get_prop("time-pos"))

    def seek(seconds):
        s.send(f"mpv seek {seconds} absolute+exact")
        return wait(position, lambda x: abs(x - seconds) < .05, f"seek to {seconds}")

    driver["focus_test_window"](s)
    s.open_and_wait(movie)
    assert s.pause_playback()
    s.resize(1160, 740)
    first = note.open()
    assert first["bytes"] == 0
    note.focus()
    keys(*(["enter"] * 36))
    long_note = until(lambda d: d["bytes"] == 36 and d["painted"] == d["revision"]
                      and d["scroll"] > 0, "scroll to caret")
    start = time.perf_counter()
    keys(*"abcdefghij")
    typed = until(lambda d: d["bytes"] == 46 and d["painted"] == d["revision"], "type")
    assert typed["layouts"] > long_note["layouts"]
    print("10 keys through driver, ms", round((time.perf_counter() - start) * 1000, 1))
    x, y = first["bounds"][:2]
    start = time.perf_counter()
    assert reply(s, f"wheel {x+25} {y+35} 4") == "ok"
    moved = until(lambda d: d["scroll"] < typed["scroll"] and d["paints"] > typed["paints"], "scroll up")
    print("Wheel through driver, ms", round((time.perf_counter() - start) * 1000, 1),
          "extra layouts", moved["layouts"] - typed["layouts"])
    assert moved["layouts"] == typed["layouts"]

    keys(mod + "-a", "backspace", "a", "b", "a", mod + "-f")
    find = wait(note.focused_form, lambda r: r and r["h"] < 60, "find field")
    keys("a", "enter")
    until(lambda d: d["searching"] and d["selected"] == 1
          and d["bounds"][1] > first["bounds"][1], "find text")
    click("replacement")
    replace = wait(note.focused_form, lambda r: r and r["y"] >= find["y"] + find["h"], "replace field")
    keys("q", "w")
    click("replace-all")
    until(lambda d: d["bytes"] == 5, "replace all")
    keys("escape")
    until(lambda d: d["focused"] and not d["searching"] and "query" not in d["controls"], "dismiss find")
    keys(mod + "-z")
    until(lambda d: d["bytes"] == 3, "undo replace all")
    keys(mod + "-a", "backspace")
    note.more("find")
    wait(note.focused_form, lambda r: r == find, "open find through More")
    # The editor is in the Tab cycle only while it is mounted. Preview
    # dismisses both search fields, and Edit must not revive their focus.
    keys("tab")
    wait(note.focused_form, lambda r: r == replace, "Tab to replace")
    keys("tab")
    wait(note.focused_form, lambda r: r and r["h"] > 60, "wrap to editor")
    keys("shift-tab")
    wait(note.focused_form, lambda r: r == replace, "wrap back to replace")
    keys("shift-tab")
    wait(note.focused_form, lambda r: r == find, "return to find")
    note.preview()
    assert note.edit()["bounds"] == first["bounds"]
    keys("tab")
    wait(note.focused_form, lambda r: r and r["h"] > 60, "Tab skips dismissed search")

    click("format")
    formats = until(lambda d: d["menu"] == "Formats" and "format-11" in d["controls"], "block formats")
    rows = [formats["controls"][f"format-{i}"] for i in range(12)]
    assert all(a[1] + a[3] <= b[1] for a, b in zip(rows, rows[1:]))
    assert formats["bounds"] == first["bounds"]
    click("format-1")
    until(lambda d: d["bytes"] == 3 and not d["menu"] and "format-1" not in d["controls"], "heading")
    keys(mod + "-z")
    until(lambda d: d["bytes"] == 0, "undo heading")
    keys("/", "up")
    until(lambda d: d["slash"] == 11 and "format-11" in d["controls"], "slash wraps up")
    keys("escape")
    until(lambda d: not d["bytes"] and "format-0" not in d["controls"], "cancel slash")
    keys("/", "down", "down", "down")
    until(lambda d: d["slash"] == 3 and "format-3" in d["controls"], "slash selects task")
    snap("format")
    keys("enter")
    until(lambda d: d["bytes"] == 6 and "format-3" not in d["controls"], "task from slash menu")
    keys(*"task")
    task = until(lambda d: d["bytes"] == 10 and "line" in d["controls"], "task content")
    x, y, _, h = task["controls"]["line"]
    note.point(x + 1, y + h / 2)
    checked = until(lambda d: d["revision"] == task["revision"] + 1, "toggle checkbox")
    note.save(checked["revision"])
    assert path.read_bytes() == b"- [x] task"
    keys("tab")
    until(lambda d: d["bytes"] == 12, "indent task")
    keys("shift-tab")
    until(lambda d: d["bytes"] == 10, "outdent task")
    keys(mod + "-a", "a", mod + "-a", mod + "-b")
    until(lambda d: d["bytes"] == 5, "bold selection")
    keys(mod + "-z")
    until(lambda d: d["bytes"] == 1, "undo bold")
    keys(mod + "-a", "backspace", "1", ".", "space", "a", "enter")
    until(lambda d: d["bytes"] == 8, "continue numbered list")
    keys("enter")
    until(lambda d: d["bytes"] == 5, "exit empty item")

    keys(mod + "-a", "backspace", *"abcdefghij")
    plain = until(lambda d: d["bytes"] == 10 and "line" in d["controls"], "paint text for drag")
    x, y, w, h = plain["controls"]["line"]
    end = (x + w, y + h / 2)
    note.drag("start", (x + 0.5, y + h / 2))
    note.drag("move", end)
    until(lambda d: d["dragging"] and d["selected"] == 10 and "text-0" not in d["controls"],
          "no selection footer while dragging")
    note.drag("end", end)
    selected = until(lambda d: not d["dragging"] and "text-7" in d["controls"], "text selection footer")
    assert not selected["scale"] and "format" not in selected["controls"]
    assert selected["bounds"][:3] == plain["bounds"][:3]
    assert all(selected["controls"][f"text-{i}"][1] >= bottom(selected["bounds"]) for i in range(8))
    snap("text-selection")
    click("text-0")
    bold = until(lambda d: d["bytes"] == plain["bytes"] + 4, "bold via footer")
    note.save(bold["revision"])
    assert path.read_bytes() == b"**abcdefghij**"
    keys(mod + "-z", "escape")
    until(lambda d: d["bytes"] == 10 and "format" in d["controls"]
          and "text-0" not in d["controls"], "undo and dismiss selection")
    keys(mod + "-a", "backspace")
    until(lambda d: d["bytes"] == 0, "reset note")

    before = seek(1.25)
    note.more("Navigate")
    nav = until(lambda d: d["menu"] == "Navigate" and "forward" in d["controls"], "frame navigation")
    assert {"back", "forward", "prev", "next"} <= nav["controls"].keys()
    click("forward")
    wait(position, lambda x: x > before + .025, "step forward")
    click("back")
    wait(position, lambda x: abs(x - before) < .025, "step back")
    note.dismiss_more()
    click("time")
    time_note = until(lambda d: d["timestamp_bytes"] == 5 and d["bytes"] > 80, "compact timestamp")
    note.save(time_note["revision"])
    assert re.fullmatch(rb"\[\d\d:\d\d:\d\d\.\d{3}\]\(#t=\d+&media=[a-f0-9]{64}\) ", path.read_bytes())
    keys(mod + "-z")
    until(lambda d: d["bytes"] == 0, "undo standalone timestamp")
    click("frame")
    frame = until(lambda d: d["bytes"] > 150 and not d["working"] and "cue" in d["controls"],
                  "frame and anchor")
    photos = list(s.private_dir.rglob("*.jpg"))
    assert any(p.read_bytes().startswith(b"\xff\xd8") and len(p.stem) == 64 for p in photos)
    original = {p: p.read_bytes() for p in photos}
    click("cue")
    cue = until(lambda d: d["bytes"] > frame["bytes"] + 100 and d["timestamp_bytes"] == 5
                and all(d["frame_hit"]), "subtitle quotation")
    assert cue["bounds"] == first["bounds"] and not cue["selected"]
    assert bottom(cue["bounds"]) >= 690 and cue["controls"]["time"][1] >= bottom(cue["bounds"])
    snap("editor")
    seek(5)
    image = note.select_image(100)
    assert image["bounds"][:3] == cue["bounds"][:3] and position() >= 4.9
    assert abs(image["image"][2] - (image["bounds"][2] - 10)) < 2
    assert image["controls"]["half"][1] >= bottom(image["bounds"])
    assert "format" not in image["controls"]
    snap("image-selection")

    caption = note.caption()
    keys("x")
    click("more")
    menu = until(lambda d: d["menu"] == "More" and "expand" in d["controls"], "More during caption")
    assert not {"find", "preview"} & menu["controls"].keys()
    note.dismiss_more()
    driver["click"](s, caption)
    keys("escape")
    note.image(100, "cancel caption")
    note.preview()
    note.edit()
    note.select_image(100)
    keys("tab")
    wait(note.focused_form, lambda r: r and r["h"] > 60, "Tab skips dismissed caption")
    assert doc()["revision"] == image["revision"]

    click("half")
    half = note.image(50, "half width")
    x, y, w, h = half["image"]
    assert half["bytes"] > cue["bytes"] and half["bounds"] == image["bounds"]
    assert abs(w * 2 - image["image"][2]) < 2 and abs(x - image["image"][0]) < 2
    snap("image-half")
    click("full")
    assert note.image(100, "full width")["image"] == image["image"]
    keys(mod + "-z")
    assert note.image(50, "undo full width")["image"] == half["image"]
    previous = doc()["revision"]
    note.pull((x + w, y + h), (x + w * 1.34, y + h * 1.34))
    dragged = until(lambda d: 65 <= d["scale"] <= 69 and d["image"][2] > w * 1.3, "corner drag")
    assert dragged["revision"] == previous + 1 and abs(dragged["image"][0] - x) < 2
    snap("image-drag")
    keys(mod + "-z")
    assert note.image(50, "single undo for drag")["image"] == half["image"]
    editing = note.crop()
    x, y, w, h = editing["image"]
    note.pull((x, y), (x + w * .3, y + h * .12))
    snap("image-crop")
    assert doc()["revision"] == editing["revision"]
    click("crop-apply")
    clipped = note.image(50, "commit crop")
    assert clipped["revision"] == editing["revision"] + 1 and clipped["image"][3] > h + 12
    note.caption()
    keys(*"pic", "enter")
    captioned = note.image(50, "save caption")
    assert captioned["revision"] == clipped["revision"] + 1 and captioned["bytes"] != clipped["bytes"]
    snap("image-caption")
    note.image_action("reset")
    assert note.image(100, "reset presentation")["bytes"] < captioned["bytes"]
    for previous, label in [(captioned, "reset"), (clipped, "caption"), (half, "crop"), (image, "resize")]:
        keys(mod + "-z")
        undone = until(lambda d: d["bytes"] == previous["bytes"] and d["scale"] == previous["scale"]
                       and d["painted"] == d["revision"] and d["image"] == previous["image"],
                       f"undo {label}")
    assert undone["controls"]["half"] == image["controls"]["half"]
    assert all(p.read_bytes() == contents for p, contents in original.items())
    note.image_action("replay")
    wait(position, lambda x: abs(x - before) < .05, "frame menu jump")
    seek(6)
    click("timestamp")
    wait(position, lambda x: abs(x - before) < .05, "inline compact timestamp jump")
    until(lambda d: not d["selected"] and "format" in d["controls"], "timestamp clears image selection")

    note.more("Appearance")
    view = until(lambda d: d["menu"] == "Appearance" and "Source" in d["controls"], "appearance")
    click("zoom-in")
    until(lambda d: d["zoom"] == view["zoom"] + 1, "increase font")
    click("zoom-out")
    until(lambda d: d["zoom"] == view["zoom"], "restore font")
    click("Focus")
    until(lambda d: "format" not in d["controls"], "body only")
    click("Focus")
    until(lambda d: "format" in d["controls"], "restore footer")
    click("Source")
    raw = until(lambda d: d["source"] and "timestamp" not in d["controls"], "raw Markdown")
    assert raw["bytes"] == cue["bytes"] and "half" not in raw["controls"]
    note.dismiss_more()
    snap("source")
    note.more("Appearance")
    click("Source")
    until(lambda d: not d["source"] and d["timestamp_bytes"] == 5, "restore compact references")
    note.dismiss_more()
    note.preview()
    snap("preview")
    seek(6)
    x, y, w, h = note.bounds("preview-link")
    point = (x + w / 2, y + h / 2)
    # InteractiveText registers its release listener in the paint after press.
    renders = s.query_ui_json()["renders"]
    note.drag("start", point)
    wait(s.query_ui_json, lambda ui: ui["renders"] > renders, "preview link press painted")
    note.drag("end", point)
    wait(position, lambda x: abs(x - before) < .05, "preview link jump")
    note.edit()

    click("Transcript")
    until(lambda d: d["tab"] == "Transcript" and d["hits"] and "clip" in d["controls"], "transcript")
    click("clip")
    until(lambda d: d["consent"] and "deny" in d["controls"], "audio consent")
    snap("consent")
    click("deny")
    until(lambda d: not d["consent"] and "clip" in d["controls"], "withdraw consent")
    assert not received
    click("clip")
    until(lambda d: d["consent"] and "confirm" in d["controls"], "second consent")
    assert not received
    click("confirm")
    result = until(lambda d: d["lines"] == 1 and not d["working"] and "insert" in d["controls"],
                   "transcription", timeout=20)
    assert len(received) == 1 and result["bytes"] == cue["bytes"]
    x, y, w, h = result["controls"]["insert"]
    renders = s.query_ui_json()["renders"]
    s.move_mouse(x + w / 2, y + h / 2)
    wait(s.query_ui_json, lambda ui: ui["renders"] > renders, "transcript insert button on hover")
    snap("transcript")
    click("insert")
    until(lambda d: d["tab"] == "Body" and d["bytes"] > cue["bytes"] + 95
          and d["painted"] == d["revision"], "insert transcript and return to editor")
    note.focus()
    note.select_image(100)
    click("half")
    half = note.image(50, "half width after transcription")
    assert abs(half["image"][0] - image["image"][0]) < 2
    box = note.crop()
    x, y, w, h = box["image"]
    corner, inward = (x + w, y + h), (x + w * .7, y + h * .92)
    note.pull(corner, inward)
    keys("escape")
    cancelled = note.image(50, "cancel crop")
    assert cancelled["revision"] == box["revision"] and cancelled["image"] == half["image"]
    note.crop()
    note.pull(corner, inward)
    keys("enter")
    clipped = note.image(50, "commit crop with enter")
    assert clipped["revision"] == box["revision"] + 1 and clipped["image"][3] > h + 12
    note.caption()
    keys(*"frame", "enter")
    edited = note.image(50, "caption saved")
    assert edited["revision"] == clipped["revision"] + 1
    keys(mod + "-s")
    note.save(edited["revision"])
    saved = path.read_bytes()
    assert len(saved) == edited["bytes"] and "Demo cue 字幕".encode() in saved
    assert re.search(rb'!\[frame\]\(attachment:[a-f0-9]{64} "50% left \d+,\d+,\d+,\d+"\)', saved)
    assert saved.count(b"](#t=") == 3
    click("close")
    wait(note.state, lambda a: not a["panels"] and not a["confirm"], "close notebook")
    restored = note.open()
    assert restored["session"] != first["session"] and restored["bytes"] == edited["bytes"]
    note.focus()
    restored_frame = note.select_image(50)
    assert restored_frame["image"] == edited["image"] and restored_frame["image"][3] > h + 12
    assert all(p.read_bytes() == contents for p, contents in original.items())
    keys("escape")
    until(lambda d: not d["selected"] and "format" in d["controls"], "dismiss image")
    snap("restored")
    note.preview()
    snap("saved")
    note.edit()
    click("Transcript")
    until(lambda d: d["tab"] == "Transcript" and d["hits"] >= 2, "reopened saved excerpts")
    click("switch")
    until(lambda d: d["menu"] == "Notes" and d["history"] == 1 and "general" in d["controls"],
          "saved general note in title menu")
    click("general")
    until(lambda d: not d["menu"] and d["tab"] == "Body" and d["session"] == restored["session"],
          "reopen from title menu")
    click("Transcript")
    until(lambda d: d["tab"] == "Transcript" and "follow" in d["controls"], "saved excerpts")
    for stop in (True, False):
        click("follow")
        until(lambda d: d["consent"] and "confirm" in d["controls"], "follow consent")
        click("confirm")
        until(lambda d: d["working"] and "stop" in d["controls"], "follow waits for playback")
        assert len(received) == 1
        if stop:
            click("stop")
            until(lambda d: not d["working"] and not d["consent"] and "follow" in d["controls"],
                  "stop follow and require fresh consent")
    s.send("mpv set speed 3")
    s.send("mpv set pause no")
    until(lambda d: d["lines"] >= 1 and d["working"], "follow transcript", timeout=15)
    assert len(received) >= 2
    assert s.pause_playback()
    seek(1)
    until(lambda d: not d["working"] and "follow" in d["controls"], "seek cancels transcription")
    assert doc()["bytes"] == restored["bytes"] and path.read_bytes() == saved
    print("PASS editor layout and scroll, find/replace and focus, slash and block menus, lists, "
          "selection footer, timestamp, frame stepping, subtitle, resize, crop, caption, image menu, "
          "undo, JPEG integrity, source, preview, consent, transcript insertion, save/reopen, "
          "follow, stop and seek cancellation")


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

    note = Notebook(s)
    until, click = note.until, note.click
    driver["focus_test_window"](s)
    s.open_and_wait(movie)
    assert s.pause_playback()
    s.resize(1160, 740)
    s.send("mpv seek 0 absolute+exact")
    wait(lambda: float(s.get_prop("time-pos")), lambda pos: abs(pos) < .05, "start at first excerpt")
    note.open()
    click("Transcript")
    until(lambda d: d["tab"] == "Transcript" and d["hits"] == count, "time-linked notes")
    x, y, w, h = note.bounds("first-hit")
    assert reply(s, f"wheel {x+w/2} {y+h/2} -4") == "ok"
    until(lambda d: d["manual"] and "resume" in d["controls"], "manual scroll suspends follow")
    click("resume")
    until(lambda d: not d["manual"] and "resume" not in d["controls"], "resume tracking")
    before = float(s.get_prop("time-pos"))
    click("reader-search")
    wait(note.focused_form, lambda r: r and r["h"] < 60, "focus transcript search")
    note.keys(*"match")
    until(lambda d: d["hits"] == 2 and d["hit"] == 0, "case insensitive search")
    click("hit-next")
    until(lambda d: d["hit"] == 1, "browse next result")
    click("hit-prev")
    until(lambda d: d["hit"] == 0, "browse previous result")
    assert abs(float(s.get_prop("time-pos")) - before) < 0.05
    click("first-hit")
    wait(lambda: float(s.get_prop("time-pos")), lambda pos: abs(pos - 3) < 0.1, "click result to seek")
    click("reader-search")
    note.keys(driver["MOD"] + "-a")
    for stroke, hits in [("k", count - 2), ("z", 0), ("backspace", count - 2)]:
        note.keys(stroke)
        until(lambda d: d["hits"] == hits, f"folded search after {stroke}")
    assert abs(float(s.get_prop("time-pos")) - 3) < 0.1
    click("first-hit")
    wait(lambda: float(s.get_prop("time-pos")), lambda pos: abs(pos - 2) < 0.1, "first restored match")
    click("Body")
    until(lambda d: d["tab"] == "Body" and d["bytes"] == len(source)
          and "format" in d["controls"], "unchanged note")
    assert (root / "notes.md").read_bytes() == source
    print("PASS transcript search, manual scroll, follow and click-to-seek")


def exercise_media_notes(s, movie):
    """Switch notes through the title menu and protect real drafts and external edits."""
    note = Notebook(s)
    until, keys, click = note.until, note.keys, note.click
    mod = driver["MOD"]
    driver["focus_test_window"](s)
    s.resize(1160, 740)
    s.open_and_wait(movie)
    assert s.pause_playback()
    first = note.open(media=True)
    note.focus()
    keys("a")
    draft = until(lambda d: d["bytes"] == 1, "movie draft")

    sound = movie.with_suffix(".m4a")
    s.send(f"open {sound}")
    wait(lambda: s.get_prop("path") or "", lambda p: p.endswith(sound.name), "audio")
    assert s.pause_playback()
    until(lambda d: "time" not in d["controls"], "previous note loses media controls")
    click("switch")
    click("playing")
    audio = until(lambda d: d["session"] != first["session"] and "time" in d["controls"], "audio note")
    assert audio["bytes"] == 0 and "frame" not in audio["controls"]
    state = note.state()
    assert len(state["panels"]) == 1 and len(state["docs"]) == 2
    previous = next(d for d in state["docs"] if d["session"] == first["session"])
    assert previous["bytes"] == 1 and previous["revision"] == draft["revision"]
    click("switch")
    until(lambda d: d["history"] == 1 and "recent" in d["controls"], "recent movie note")
    click("history-search")
    wait(note.focused_form, lambda r: r and r["h"] < 60, "search notes")
    keys(*"zzzz")
    until(lambda d: not {"recent", "general", "playing"} & d["controls"].keys(), "no matching notes")
    keys(mod + "-a", "backspace")
    click("recent")
    again = until(lambda d: d["session"] == first["session"] and d["paints"] > previous["paints"]
                  and not d["menu"], "restore movie draft from recent notes")
    assert again["bytes"] == 1 and "time" not in again["controls"]
    s.open_and_wait(movie)
    assert s.pause_playback()
    until(lambda d: d["session"] == first["session"] and "frame" in d["controls"], "return to movie")
    note.focus()
    keys(mod + "-s")
    note.save(again["revision"])
    path, = s.private_dir.rglob("notes/*.md")
    assert path.read_bytes() == b"a"

    # A temporary write failure is retryable, unlike an external edit.
    lock = path.with_suffix(".lock")
    parked = lock.with_suffix(".parked")
    lock.rename(parked)
    try:
        lock.mkdir()
        keys("end", "b", mod + "-s")
        failed = until(lambda d: d["failed"] and "retry" in d["controls"], "retryable save failure")
        assert not failed["conflict"] and failed["accepted"] == again["revision"]
        assert failed["bytes"] == 2 and path.read_bytes() == b"a"
    finally:
        lock.rmdir()
        parked.rename(lock)
    click("retry")
    note.save(failed["revision"])
    assert path.read_bytes() == b"ab"

    path.write_bytes(b"external edit")
    keys("end", "c")
    pending = until(lambda d: d["bytes"] == 3, "new draft")
    # Wait for the debounce itself. An explicit save must not clear a conflict.
    conflict = until(lambda d: d["failed"] and d["conflict"] and "reopen" in d["controls"],
                     "autosave detects external edit")
    assert conflict["accepted"] == failed["revision"] and conflict["revision"] == pending["revision"]
    assert "copy" in conflict["controls"] and "retry" not in conflict["controls"]
    keys(mod + "-s")
    assert note.doc()["conflict"] and path.read_bytes() == b"external edit"
    click("close")
    wait(note.state, lambda a: a["confirm"] and a["panels"], "warn before losing unsaved draft")
    paints = note.doc()["paints"]
    keys("escape")
    wait(note.state, lambda a: not a["confirm"] and a["panels"], "keep editing")
    restored = until(lambda d: d["focused"] and d["paints"] > paints and "reopen" in d["controls"],
                     "conflict actions repainted after dismissing confirmation")
    assert restored["revision"] == pending["revision"] and restored["bytes"] == 3
    click("reopen")
    loaded = until(lambda d: not d["failed"] and d["revision"] == d["accepted"]
                   and d["bytes"] == len(b"external edit") and "reopen" not in d["controls"],
                   "use disk version")
    assert loaded["revision"] > pending["revision"] and path.read_bytes() == b"external edit"
    note.focus()
    keys(mod + "-z")
    recovered = until(lambda d: d["bytes"] == 3 and d["revision"] > loaded["revision"], "undo reload")
    note.save(recovered["revision"])
    assert path.read_bytes() == b"abc"
    keys("end", "d")
    click("close")
    wait(note.state, lambda a: not a["confirm"] and not a["docs"] and not a["panels"],
         "save on close without a dialog")
    assert path.read_bytes() == b"abcd"
    assert s.get_prop("pause") == "yes", "document input reached the player"
    print("PASS media isolation, title menu, history search, autosave, retry, conflict, "
          "close confirmation, reopen and undo, save on close")


def exercise_page(s, movie, output):
    """Expand the notebook over the whole window with no media, audio and video."""
    def state():
        return json.loads(reply(s, "panel-state"))

    def page(want, label):
        return wait(lambda: state()["page"],
                    lambda p: all(p[k] == v for k, v in want.items()), label)

    note = Notebook(s)

    def note_width(low, high, label):
        return note.until(lambda d: d["revision"] and low < d["bounds"][2] < high, label)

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
    assert not {"time", "frame", "cue", "Transcript"} & note.doc()["controls"].keys()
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
    note.more("picture")
    page({"sidebar": True, "picture": False, "caption": False}, "hide the picture and caption")
    drawn("yes")
    before = float(s.get_prop("time-pos"))
    key("right")
    wait(lambda: float(s.get_prop("time-pos")), lambda x: x > before + 3, "shortcuts without a picture")
    note.more("picture")
    page({"picture": True}, "show the picture")
    key("v")
    page({"caption": False}, "the user hides subtitles")
    drawn("no")
    key("v")
    page({"caption": True}, "the user shows subtitles")
    drawn("no")
    key("i")
    info = wait(lambda: s.query_ui_json()["bounds"]["info"], lambda b: b and b["h"] > 200, "details card")
    # The picture and subtitles now occupy the right column. The details card
    # stays within the editor, above the dock, even with the notes list open.
    picture = wait(lambda: driver["video_rect"](s), lambda b: b and b[0] > 0, "picture column")
    dock = wait(lambda: s.query_ui_json()["bounds"]["dock"], bool, "notebook dock")
    assert 0 <= info["x"] and info["x"] + info["w"] <= picture[0], (info, picture)
    assert 0 <= info["y"] and info["y"] + info["h"] <= dock["y"], (info, dock)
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
    sidebar()
    note.until(lambda d: d["menu"] == "Notes" and "general" in d["controls"], "narrow title menu")
    note.click("general")
    note.until(lambda d: not d["menu"], "dismiss narrow title menu")
    snap("page-narrow")
    s.resize(1280, 800)

    sound = movie.with_suffix(".m4a")
    s.send(f"open {sound}")
    wait(lambda: s.get_prop("path") or "", lambda p: p.endswith(sound.name), "audio")
    page({"sidebar": True, "media": True, "picture": False}, "audio has no picture area")
    note.until(lambda d: "time" in d["controls"] and "frame" not in d["controls"], "audio footer")
    snap("page-audio")
    s.send("sidebar playlist")
    page({"open": 0}, "asking for the playlist returns the note to the side")
    note_width(200, 400, "note beside the player")
    drawn("yes")
    note.more("expand")
    page({"open": opened["open"], "sidebar": True, "media": True, "picture": False}, "expand from More")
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
