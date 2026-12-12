#!/usr/bin/env python3
"""Exercise local culling in real GPUI windows with disposable profiles and synthetic PNGs."""

import argparse
import json
from pathlib import Path
import runpy
import tempfile

from run_evidence import record_run

ROOT = Path(__file__).resolve().parents[1]
UI = runpy.run_path(str(ROOT / "scripts/test-window-interactions.py"))
check, click, interaction, key, reply, wait = (UI[k] for k in ("check", "click", "interaction", "key", "reply", "wait"))
MOD = UI["MOD"]


def marks(stars, color):
    return {"rating": stars, "color": color,
            "markers": {"seed": {"id": "seed", "position_ms": "0", "label": "keep", "color": "orange"}}}


def mark_summary(records, expected, target):
    """Report an unexpected write without logging paths, marker text or arbitrary JSON."""
    if not isinstance(records, dict):
        return "invalid annotation root"
    row = records.get(target)
    details = "missing or invalid target"
    if isinstance(row, dict):
        rating, color = row.get("rating"), row.get("color", "invalid")
        if type(rating) is not int or not 0 <= rating <= 5:
            rating = "invalid"
        if color not in (None, "red", "orange", "yellow", "green", "blue", "purple", "gray"):
            color = "invalid"
        same_markers = row.get("markers") == expected[target]["markers"]
        details = (f"rating={rating}, color={color}, markers_match={same_markers}, "
                   f"fields_match={row.keys() == expected[target].keys()}")
    siblings = sum(records.get(k) != v for k, v in expected.items() if k != target)
    return f"{details}, changed_siblings={siblings}, extra_records={len(records.keys() - expected.keys())}"


def read_saved_mark(s, db, seed, target, stars, color, *, after_click=None):
    observed_count = None
    if after_click is not None:
        button, count = after_click
        # Windows acknowledges PostMessageW before GPUI handles the mouse-up.
        # Idle alone also describes the state before dispatch. Each click in
        # this filtered sequence changes membership (1 -> 0 -> 1 -> 0).
        def progress():
            state = interaction(s)
            ui = state["photo_culling"]
            if state["media_ready"] and ui:
                return {k: ui[k] for k in ("busy", "filter", "matches", "undo", "redo")}
            return None

        expected_ui = dict(busy=False, filter=True, matches=count, undo=True, redo=button == "photo_undo-0")
        observed = wait(progress, lambda ui: ui == expected_ui, f"{button} to commit {expected_ui}")
        observed_count = observed["matches"]

    records = UI["read_photo_marks"](s, db)
    expected = {**seed, target: marks(stars, color)}
    if records != expected or any(type(row["rating"]) is not int for row in records.values()):
        step = after_click[0] if after_click else "annotation check"
        raise AssertionError(f"{step}: expected {stars} stars, {color} with unchanged markers and siblings, "
                             f"observed {mark_summary(records, expected, target)}")
    return records[target], observed_count


def verify_observations(observed):
    expected = {
        "counts": [4, 2, 1, 2, 1, 4, 3, 2, 1, 0, 1, 0, 4, 2, 1],
        "ratings": [4, 0, 4, 2, 2, 2],
        "labels": ["blue", "green", "blue", "green"],
        "opened": ["a.png", "b.png", "a.png"],
        "private_controls": None,
        "windows": 2,
    }
    if observed != expected or any(type(n) is not int for n in observed["counts"] + observed["ratings"]):
        raise ValueError("unexpected photo culling observations")


def exercise(s, photos, db, seed):
    a, b = photos[:2]
    counts, ratings, labels, opened = [], [], [], []

    def ready():
        state = interaction(s)
        ui = state["photo_culling"]
        return ui if state["media_ready"] and ui and not ui["busy"] else None

    def expect(**values):
        def matches(state):
            return state and all(state[k] == v for k, v in values.items())
        ui = wait(ready, matches, f"culling controls {values}")
        if "matches" in values:
            counts.append(ui["matches"])
        return ui

    def at(path):
        def current():
            media = s.get_prop("path")
            return Path(media).resolve() if media and ready() else None
        actual = wait(current, lambda p: p == path, f"ready photo {path.name}")
        opened.append(actual.name)

    def press(name):
        if not s.query_ui_json()["bounds"]["info"]:
            key(s, "i")
            wait(s.query_ui_json, lambda view: view["bounds"]["info"], "open details")
        # All actions below use painted button bounds and real clicks. Scroll the
        # existing inspector to reveal controls on short displays.
        before = s.query_ui_json()["renders"]
        check(reply(s, "scroll-info-end") == "true", "details did not open")
        wait(s.query_ui_json, lambda view: view["renders"] > before, "inspector layout")
        ui = wait(ready, lambda state: state and name in state["controls"], name)
        click(s, ui["controls"][name])

    def saved(stars, color, *, record_rating=False, record_label=False, after_click=None):
        row, count = read_saved_mark(s, db, seed, a.as_uri(), stars, color, after_click=after_click)
        if count is not None:
            counts.append(count)
        if record_rating:
            ratings.append(row["rating"])
        if record_label:
            labels.append(row["color"])

    s.open_and_wait(a)
    reply(s, "focus-window 0")
    s.resize(1100, 820)
    at(a)
    first = interaction(s)["window_id"]
    expect(auto=False, filter=False, matches=4, undo=False, redo=False)
    press("rating-filter-1")  # unrated
    expect(filter=True, matches=2)
    press("auto-0")
    expect(auto=True)
    key(s, "4")
    at(b)
    saved(4, "green", record_rating=True)
    expect(matches=1, undo=True)

    # Plugin discovery can invalidate the empty modal slot while the user
    # types. Undo must still edit the query, never the photo that left the filter.
    def palette_state():
        row = interaction(s)
        return row["palette_open"], row["palette_focus"], row["viewport_focus"], row["query_chars"]

    key(s, f"{MOD}-p")
    wait(palette_state, lambda state: state == (True, True, False, 0), "palette input focus")
    key(s, "a")
    wait(palette_state, lambda state: state == (True, True, False, 1), "text entry")
    check(reply(s, "refresh-plugin-modal") == "true", "plugin modal refresh was not consumed")
    refreshed = palette_state()
    check(refreshed == (True, True, False, 1), f"plugin refresh stole palette focus {refreshed}")
    key(s, f"{MOD}-z")
    wait(palette_state, lambda state: state == (True, True, False, 0), "text undo in the palette")
    key(s, "escape")
    wait(palette_state, lambda state: state == (False, False, True, 0), "photo focus")
    saved(4, "green")
    key(s, f"{MOD}-z")
    saved(0, "green", record_rating=True)
    expect(matches=2, undo=False, redo=True)
    key(s, f"{MOD}-shift-z")
    saved(4, "green", record_rating=True)
    expect(matches=1, undo=True, redo=False)

    press("auto-0")
    expect(auto=False)
    press("clear-filter-0")
    expect(filter=False, matches=4)
    press("rating-filter-10")  # at least four
    expect(matches=3)
    press("color-filter-4")  # green
    expect(matches=2)
    press("rating-filter-5")  # exactly four
    expect(matches=1)
    key(s, "right")
    at(a)
    for button, color, count in (("label-5", "blue", 0), ("photo_undo-0", "green", 1),
                                 ("photo_redo-0", "blue", 0)):
        press(button)
        saved(4, color, record_label=True, after_click=(button, count))
    press("clear-filter-0")
    expect(filter=False, matches=4)
    press("rating-filter-5")
    expect(matches=2)

    # Both windows share disk state, but only the initiating window owns undo.
    reply(s, f"new-window {a}")
    wait(lambda: interaction(s), lambda state: state["window_id"] != first, "peer window")
    expect(undo=False, redo=False, filter=False, auto=False)
    key(s, "2")
    saved(2, "blue", record_rating=True)
    windows = json.loads(reply(s, "windows"))
    original = next(w["index"] for w in windows if w["id"] == first)
    reply(s, f"focus-window {original}")
    wait(lambda: interaction(s), lambda row: row["window_id"] == first, "first window")
    expect(matches=1)
    key(s, f"{MOD}-z")  # independent color is safe
    saved(2, "green", record_rating=True, record_label=True)
    key(s, f"{MOD}-z")  # stale star value must be rejected
    wait(s.query_ui_line, lambda line: "Photo mark changed elsewhere" in line, "conflict toast")
    saved(2, "green", record_rating=True)
    return {"counts": counts, "ratings": ratings, "labels": labels, "opened": opened, "windows": len(windows)}


def private_controls(binary, photo, seed):
    # Do not toggle global recent-document state in a running app.
    profile = tempfile.TemporaryDirectory(prefix="iris-photo-private-")
    with profile as directory:
        root = Path(directory)
        (root / "settings.conf").write_text("locale = en\nprivacy_mode = true\n", encoding="utf-8")
        original = json.dumps(seed).encode()
        db = root / "annotations.json"
        db.write_bytes(original)
        with UI["IrisHarnessSession"](binary, timeout=15, profile=profile) as s:
            s.open_and_wait(photo)
            reply(s, "focus-window 0")
            wait(lambda: interaction(s), lambda row: row["privacy"] and row["media_ready"], "private photo")
            key(s, "i")
            wait(s.query_ui_json, lambda view: view["bounds"]["info"], "private details")
            for stroke in (f"{MOD}-z", f"{MOD}-shift-z", "5"):
                key(s, stroke)
            wait(s.query_ui_line, lambda text: "Annotations are unavailable" in text, "private write denial")
            hidden = interaction(s)["photo_culling"]
        check(db.read_bytes() == original, "private profile was changed")
        return hidden


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--release", action="store_true", help="record a release devtools build")
    args = parser.parse_args()
    binary = args.bin.resolve()
    result = ROOT / "target/v2-contracts/photo-culling.json"
    with (tempfile.TemporaryDirectory(prefix="iris-photo-cull-") as tmp,
          record_run(ROOT, {"photo-culling": result}, "release" if args.release else "debug") as run):
        executable = run.watch(binary)
        album = Path(tmp).resolve() / "Photo 测试"
        png = UI["ui"]["write_synthetic_test_png"]
        photos = [png(album / f"{letter}.png", 480 + i * 40, 360) for i, letter in enumerate("abcd")]
        fixtures = {path.name: run.watch(path) for path in photos}
        seed = {photos[0].as_uri(): marks(0, "green"), photos[2].as_uri(): marks(4, "red"),
                photos[3].as_uri(): marks(5, "green")}
        profile = tempfile.TemporaryDirectory(prefix="iris-photo-marks-")
        with profile as directory:
            (Path(directory) / "settings.conf").write_text("locale = en\n", encoding="utf-8")
            db = Path(directory) / "annotations.json"
            db.write_text(json.dumps(seed), encoding="utf-8")
            with UI["IrisHarnessSession"](binary, timeout=15, profile=profile) as session:
                observed = exercise(session, photos, db, seed)
            expected = {**seed, photos[0].as_uri(): marks(2, "green")}
            check(json.loads(db.read_text(encoding="utf-8")) == expected, "marks changed at shutdown")
        observed["private_controls"] = private_controls(binary, photos[0], seed)
        check(set(album.iterdir()) == set(photos), "unexpected writes in photo folder")
        verify_observations(observed)
        run.passed("photo-culling", {"observations": observed, "fixtures": fixtures,
                                      "executable_sha256": executable}, executable, fixtures)
    print(json.dumps(observed, indent=2))


if __name__ == "__main__":
    main()
