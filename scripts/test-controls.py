#!/usr/bin/env python3
"""Exercise the real kit listeners in an isolated, empty Iris devtools window."""

import argparse
from itertools import product
import json
from pathlib import Path
import runpy
import sys
import tempfile
import time

UI = runpy.run_path(str(Path(__file__).with_name("test-window-interactions.py")))
check, key, reply, wait = (UI[k] for k in ("check", "key", "reply", "wait"))
PAGES = ("buttons", "forms", "input", "feedback", "content")
THEMES = ("graphite", "paper")
SIZES = ("small", "standard", "large", "xlarge")
LOCALES = ("zh", "en")
EMPTY = dict(zoom=100, valid=False, busy=False, submitted=0, icon=False, toggle=False,
             checkbox=False, row=False, locked=False, segment=0, choice=0, text_chars=0,
             menu_open=False, menu_index=None, copy_fail=False, area_chars=0, area_lines=1,
             copied={"copy_a": False, "copy_b": False})


class Preview:
    def __init__(self, session):
        self.session = session
        self.view = {}
        self.state("open")
        self.expect(reset=True, page="buttons", focus="root", **EMPTY)

    def state(self, command="state"):
        state = json.loads(reply(self.session, "preview " + command))
        check("error" not in state, state)
        return state

    def expect(self, listener=None, *, reset=False, **expected):
        """Wait for a painted sample, then check every listener, including unrelated ones."""
        counts = self.view.get("counts", {}).copy()
        if listener:
            counts[listener] += 1

        def matches(state):
            check(state["open"], "preview closed unexpectedly")
            return (state["ready"] and all(state[k] == v for k, v in expected.items())
                    and (not listener or state["counts"][listener] >= counts[listener]))

        self.view = wait(self.state, matches, f"{listener or 'preview'} {expected}")
        actual = self.view["counts"]
        if reset:
            counts = dict.fromkeys(actual, 0)
        check(counts == actual, f"listener deliveries after {listener}: expected {counts}, got {actual}")

    def resize(self, width):
        reply(self.session, f"resize {width} 660")
        wait(self.state, lambda s: abs(s["window"]["w"] - width) <= 2
             and abs(s["window"]["h"] - 660) <= 2, f"window {width}x660")
        # A resize can update the viewport before the new layout is painted.
        self.state("page " + self.view["page"])
        self.expect(focus="root")

    def rect(self, name):
        box = self.view["bounds"][name]
        check(UI["ui"]["bounds_within_window"](box, self.view["window"], tolerance=0.5),
              f"{name} clipped at {self.view['window']}: {box}")
        if name not in ("pages", "reset", "close"):
            tabs = self.view["bounds"]["pages"]
            check(box["y"] >= tabs["y"] + tabs["h"], f"{name} behind the header: {box}")
        return box

    def point(self, name, x=0.5, *, align=None):
        box = self.rect(name)
        row = self.rect(align) if align else box
        px = box["x"] + x * box["w"]
        py = row["y"] + row["h"] / 2
        check(0 < x < 1 and box["y"] < py < box["y"] + box["h"], f"missed {name}")
        check(reply(self.session, f"click {px:.1f} {py:.1f}") != "failed", f"click {name} failed")

    def click(self, name, x=0.5, *, align=None, **expected):
        self.point(name, x, align=align)
        self.expect(name, **expected)

    def select(self, name, options, value):
        if self.view[name] != value:
            self.point("pages" if name == "page" else name, (options.index(value) + 0.5) / len(options))
            self.expect(**{name: value})

    def press(self, stroke, listener=None, **expected):
        if stroke in ("enter", "space"):
            check(reply(self.session, "key-press " + stroke) == "ok", f"{stroke} delivery failed")
        else:
            key(self.session, stroke)
        self.expect(listener, **expected)

    def blocked(self, *buttons):
        before = self.view
        for name in buttons:
            self.point(name)
        # A successful subsequent native click fences queued Windows mouse events.
        other_theme = "paper" if before["theme"] == "graphite" else "graphite"
        self.select("theme", THEMES, other_theme)
        self.expect(focus=before["focus"], tab_stop=before["tab_stop"])
        self.press("enter")
        self.press("space")
        check(all(self.view[k] == before[k] for k in EMPTY), f"disabled activation: {buttons}")

    def reset(self):
        self.point("reset")
        self.expect(reset=True, focus="root", **EMPTY)


def buttons(p):
    p.blocked("disabled", "busy_button", "fit", "submit")
    p.press("tab", focus="primary", tab_stop=True)
    check(reply(p.session, "key-press ctrl-enter") == "invalid", "accepted a modified key")
    p.expect(focus="primary")
    p.press("enter", "primary")
    p.press("tab", focus="selected")
    p.press("space", "selected")
    p.press("tab", focus="icon")
    p.press("shift-tab", focus="selected")
    p.press("tab", focus="icon")
    p.press("enter", "icon", icon=True)
    p.press("tab", focus="zoom_out")
    p.press("tab", focus="zoom_in")  # The selected Fit button is disabled at 100%.
    for name, step, back in (("zoom_in", 25, "shift-tab"), ("zoom_out", -25, "tab")):
        p.press("enter", name, zoom=100 + step)
        p.press("space", name, zoom=100 + 2 * step, focus=name, tab_stop=False)
        p.blocked(name)
        p.press(back, focus="fit", tab_stop=True)
        p.press("space", "fit", zoom=100, focus="fit", tab_stop=False)
        p.blocked("fit")
        p.press("shift-tab" if step > 0 else "tab",
                focus="zoom_out" if step > 0 else "zoom_in", tab_stop=True)
    p.click("zoom_in", zoom=125)
    p.click("zoom_out", zoom=100)
    p.click("valid", valid=True)
    p.click("submit", submitted=1)
    # Text buttons do not take keyboard focus on mouse-down. Start from the page root.
    p.select("page", PAGES, "forms")
    p.select("page", PAGES, "buttons")
    p.expect(focus="root", valid=True, submitted=1)
    for name in ("primary", "selected", "icon", "zoom_out", "zoom_in", "submit"):
        p.press("tab", focus=name, tab_stop=True)
    p.press("enter", "submit", submitted=2)
    for flag, blocked, stroke, count in (("busy", True, "space", 3), ("valid", False, "enter", 4)):
        p.click(flag, focus="submit", tab_stop=False, **{flag: blocked})
        p.blocked("submit")
        p.click(flag, focus="submit", tab_stop=True, **{flag: not blocked})
        p.press(stroke, "submit", submitted=count)
    return {name: p.view["counts"][name] for name in (
        "primary", "selected", "icon", "disabled", "busy_button", "zoom_out", "zoom_in", "fit", "submit"
    )}


def forms(p):
    p.select("page", PAGES, "forms")
    p.click("toggle", toggle=True)
    p.click("checkbox", 0.01, checkbox=True)
    p.click("locked", locked=True)
    p.point("toggle")
    p.point("checkbox")
    # The parent really is clickable. Neither disabled child may invoke it.
    p.click("form_parent", 0.8, align="toggle", checkbox=True, toggle=True)
    p.click("locked", locked=False)
    p.click("toggle", toggle=False)
    p.click("checkbox", checkbox=False)
    box = p.rect("row")
    # Leading icon, label, then the gap before the trailing checkbox.
    for offset in (box["h"] / 2, box["h"] + 10, box["w"] * 0.8):
        p.click("row", offset / box["w"], row=not p.view["row"])
    p.click("segment", 0.5, segment=1)
    p.point("segment", 0.5)  # Selecting the current option is a no-op.
    p.click("segment", 5 / 6, segment=2)
    return {k: p.view["counts"][k] for k in ("toggle", "checkbox", "form_parent", "row", "segment")}


def input_menu(p):
    p.select("page", PAGES, "input")
    p.point("field")
    p.expect(focus="field")
    p.press("a", "field", text_chars=1)
    p.click("menu", menu_open=True, focus="menu_panel")
    p.press("escape", menu_open=False, focus="menu", choice=0)
    p.press("enter", "menu", menu_open=True, focus="menu_panel")
    p.press("down", menu_index=1)
    p.press("enter", "item_1", choice=1, menu_open=False, focus="menu")
    p.press("space", "menu", menu_index=1)
    p.click("item_2", choice=2, menu_open=False, focus="menu")
    p.click("menu", menu_index=2)
    p.point("field")
    p.expect(focus="field", menu_open=False)
    p.press("b", "field", text_chars=2)
    p.press("enter", focus="root", text_chars=2)
    p.point("field")
    p.expect(focus="field")
    p.press("escape", focus="root", text_chars=2)
    return {"edits": p.view["counts"]["field"], "choice": p.view["choice"]}


def content(p):
    p.select("page", PAGES, "content")
    p.rect("rich_image")
    p.click("rich_seek")
    p.click("rich_link")
    for event, target in (("drag-start", "rich_seek"), ("drag-move", "rich_link"),
                          ("drag-end", "rich_link")):
        rect = p.rect(target)
        x, y = rect["x"] + rect["w"] / 2, rect["y"] + rect["h"] / 2
        check(reply(p.session, f"{event} {x:.1f} {y:.1f}") != "failed", event)
    p.press(UI["MOD"] + "-c", "rich_copy")
    # Both clipboard paths count synthetic copies only. Dismissing the context
    # menu must preserve the selection without invoking the underlying link.
    for dismiss in (True, False):
        rect = p.rect("rich_image")
        x, y = rect["x"] + rect["w"] / 2, rect["y"] + rect["h"] / 2
        check(reply(p.session, f"right-click {x:.1f} {y:.1f}") != "failed", "context copy")
        wait(p.state, lambda s: "rich_copy_menu" in s["bounds"], "selected text copy menu")
        p.expect()
        if dismiss:
            p.press("escape")
        else:
            p.point("rich_copy_menu")
            p.expect("rich_copy")
        wait(p.state, lambda s: "rich_copy_menu" not in s["bounds"], "copy menu dismissed")
    folded = p.rect("rich_text")["h"]
    p.point("rich_fold")
    wait(p.state, lambda s: s["ready"] and s["bounds"]["rich_text"]["h"] > folded,
         "expanded rich text")
    p.expect()
    p.point("rich_fold")
    wait(p.state, lambda s: s["ready"] and s["bounds"]["rich_text"]["h"] == folded,
         "collapsed rich text")
    p.expect()
    p.point("rich_image")
    p.expect()
    for action in ("rich_seek", "rich_link", "rich_link"):
        p.press("tab")
        p.press("enter", action)
    p.press("tab")
    p.press("enter")
    wait(p.state, lambda s: s["ready"] and s["bounds"]["rich_text"]["h"] > folded,
         "keyboard expand")
    p.press("space")
    wait(p.state, lambda s: s["ready"] and s["bounds"]["rich_text"]["h"] == folded,
         "keyboard collapse")
    p.point("area")
    p.expect(focus="field", area_chars=0, area_lines=1)
    p.press("a", "field", area_chars=1)
    heights = []
    for line in range(2, 6):
        p.press("enter", "field", focus="field", area_lines=line, area_chars=line)
        heights.append(p.rect("area")["h"])
    check(heights[0] < heights[1] < heights[2] == heights[3],
          f"expected 2–4 visible rows, then internal scrolling: {heights}")
    p.press("up", focus="field")
    p.press("b", "field", area_chars=6)
    p.press(UI["MOD"] + "-enter", "area_submit", focus="field", area_chars=6, area_lines=5)
    p.press(UI["MOD"] + "-z", "field", area_chars=5)
    p.press("escape", focus="root")
    p.select("page", PAGES, "input")
    p.select("page", PAGES, "content")
    p.expect(area_chars=5, area_lines=5)
    return {"heights": heights, "submissions": p.view["counts"]["area_submit"],
            "rich": {k: p.view["counts"][k] for k in ("rich_seek", "rich_link", "rich_copy")}}


def appearance(p):
    p.select("page", PAGES, "forms")
    values = {name: p.view[name] for name in EMPTY}
    cases = 0
    widths = {}
    for width in (960, 480):
        p.resize(width)
        for locale, size, theme in product(LOCALES, SIZES, THEMES):
            p.select("locale", LOCALES, locale)
            p.select("size", SIZES, size)
            p.select("theme", THEMES, theme)
            p.expect(locale=locale, size=size, theme=theme, **values)
            for name in ("pages", "locale", "size", "theme", "toggle", "row", "segment"):
                p.rect(name)
            # Check the entire multiline label fits and hit both ends of the same control.
            inset = 5 / p.rect("checkbox")["w"]
            p.click("checkbox", inset, checkbox=not values["checkbox"])
            p.click("checkbox", 1 - inset, **values)
            cases += 1
        widths[width] = p.rect("checkbox")["h"]
        for page, target in (("buttons", "submit"), ("input", "menu"), ("feedback", "copy_b"), ("content", "area")):
            p.select("page", PAGES, page)
            p.expect(**values)
            p.rect(target)
        p.select("page", PAGES, "forms")
    check(widths[480] > widths[960], f"long English checkbox did not wrap: {widths}")
    return {"combinations": cases, "english_xl_checkbox_heights": widths}


def feedback(p):
    p.select("page", PAGES, "feedback")
    none = EMPTY["copied"]
    first = dict(copy_a=True, copy_b=False)
    both = dict(copy_a=True, copy_b=True)
    check(p.rect("copy_a")["y"] < p.rect("copy_b")["y"], "initial order")
    p.click("copy_a", copied=first)
    p.click("copy_swap", copied=first)
    check(p.rect("copy_a")["y"] > p.rect("copy_b")["y"], "rows did not swap")
    p.click("copy_b", copied=both)
    p.click("copy_fail", copy_fail=True)
    p.click("copy_b", copied=first)
    p.click("copy_fail", copy_fail=False)
    p.select("page", PAGES, "input")
    p.select("page", PAGES, "feedback")
    p.expect(copied=none)

    p.click("copy_a", copied=first)
    p.click("copy_b", copied=both)
    start = time.monotonic()

    # Observe both success indicators throughout the first half of their lifetime.
    def still_visible(state):
        if not state["ready"]:
            return False
        check(state["copied"] == both, "feedback expired before the second click")
        return time.monotonic() - start >= 1

    wait(p.state, still_visible, "both active copy indicators")
    repeated = time.monotonic()
    p.click("copy_a", copied=both)
    p.expect(copied=first)  # B expires, while A's original deadline cannot clear it.
    p.expect(copied=none)
    elapsed = time.monotonic() - repeated
    check(elapsed >= 1.95, f"repeated copy expired after {elapsed:.3f}s")
    p.click("copy_b", copied=dict(copy_a=False, copy_b=True))
    p.reset()
    check(p.rect("copy_a")["y"] < p.rect("copy_b")["y"], "reset did not restore order")
    return {"renewed_seconds": round(elapsed, 3)}


def run(binary):
    profile = tempfile.TemporaryDirectory(prefix="iris-test-controls-")
    with profile as folder:
        settings = Path(folder) / "settings.conf"
        settings.write_text("privacy_mode = true\nauto_update = off\n", encoding="utf-8")
        with UI["IrisHarnessSession"](binary, profile=profile) as session:
            reply(session, "focus-window 0")
            before = settings.read_bytes()
            p = Preview(session)
            p.resize(960)
            report = {"buttons": buttons(p), "forms": forms(p), "input": input_menu(p),
                      "content": content(p), "appearance": appearance(p), "feedback": feedback(p)}
            p.select("page", PAGES, "input")
            p.point("field")
            p.expect(focus="field")
            p.press(UI["MOD"] + "-z", text_chars=0)
            p.press("escape", focus="root")
            key(session, "escape")
            check(not p.state()["open"], "Esc did not close the preview")
            fresh = Preview(session)
            fresh.expect(theme="graphite", locale="zh", size="standard")
            fresh.point("close")
            wait(fresh.state, lambda s: not s["open"], "close button")
            check(settings.read_bytes() == before, "preview changed the saved profile")
            UI["close_last_window"](session, "controls")
            return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--output-report", type=Path)
    args = parser.parse_args()
    try:
        UI["require_frozen_checkout"]("test-controls.py")
    except ValueError as error:
        parser.error(str(error))
    report = run(args.bin.resolve(strict=True))
    if args.output_report:
        args.output_report.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print("Controls OK: keyboard, forms, multiline, rich text, menu, copy feedback and "
          f"{report['appearance']['combinations']} layout cases.")


if __name__ == "__main__":
    try:
        main()
    except (AssertionError, KeyError, OSError, RuntimeError, TimeoutError, ValueError) as exc:
        print(f"Control test failed: {exc}", file=sys.stderr)
        sys.exit(1)
