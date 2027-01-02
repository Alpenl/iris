#!/usr/bin/env python3
"""Exercise local culling in real GPUI windows with disposable profiles and synthetic PNGs."""

import argparse
import json
from pathlib import Path
import runpy
import tempfile

from run_evidence import file_sha256, record_run

ROOT = Path(__file__).resolve().parents[1]
UI = runpy.run_path(str(ROOT / "scripts/test-window-interactions.py"))
check, click, interaction, key, reply, wait = (UI[k] for k in ("check", "click", "interaction", "key", "reply", "wait"))
MOD = UI["MOD"]


def marks(stars, color, *, rejected=False):
    return {"rating": stars, "color": color, "rejected": rejected,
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
        rejected = row.get("rejected")
        if type(rejected) is not bool:
            rejected = "invalid"
        details = (f"rating={rating}, color={color}, markers_match={same_markers}, "
                   f"rejected={rejected}, fields_match={row.keys() == expected[target].keys()}")
    siblings = sum(records.get(k) != v for k, v in expected.items() if k != target)
    return f"{details}, changed_siblings={siblings}, extra_records={len(records.keys() - expected.keys())}"


def read_saved_mark(s, db, seed, target, stars, color, *, rejected=False, after_click=None):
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
    expected = {**seed, target: marks(stars, color, rejected=rejected)}
    if records != expected or any(type(row["rating"]) is not int or type(row.get("rejected")) is not bool
                                  for row in records.values()):
        step = after_click[0] if after_click else "annotation check"
        raise AssertionError(f"{step}: expected {stars} stars, {color}, rejected={bool(rejected)} "
                             "with unchanged markers and siblings, "
                             f"observed {mark_summary(records, expected, target)}")
    return records[target], observed_count


def verify_observations(observed):
    expected = {
        "counts": [4, 2, 1, 2, 1, 4, 3, 2, 1, 0, 1, 0, 4, 2, 1, 4, 4, 3, 4, 3, 4, 3, 4, 4, 3],
        "ratings": [4, 0, 4, 2, 2, 2],
        "labels": ["blue", "green", "blue", "green"],
        "opened": ["a.png", "b.png", "a.png"],
        "rejections": [True, False, True, False, True],
        "reopened": {"matches": 3, "next": "b.png", "previous": "d.png"},
        "originals_unchanged": True,
        "private_controls": None,
        "windows": 2,
    }
    if json.dumps(observed, sort_keys=True, allow_nan=False) != json.dumps(expected, sort_keys=True):
        raise ValueError("unexpected photo culling observations")


def ready(s):
    state = interaction(s)
    ui = state["photo_culling"]
    return ui if state["media_ready"] and ui and not ui["busy"] else None


def press(s, name):
    if not s.query_ui_json()["bounds"]["info"]:
        key(s, "i")
        wait(s.query_ui_json, lambda view: view["bounds"]["info"], "open details")
    # Use the painted inspector bounds, including on short displays.
    before = s.query_ui_json()["renders"]
    check(reply(s, "scroll-info-end") == "true", "details did not open")
    wait(s.query_ui_json, lambda view: view["renders"] > before, "inspector layout")
    ui = wait(lambda: ready(s), lambda state: state and name in state["controls"], name)
    click(s, ui["controls"][name])


def at(s, path):
    wait(lambda: s.media_is_ready(path) and ready(s), bool, f"ready photo {path.name}")
    return path.name


def exercise(s, photos, db, seed):
    a, b = photos[:2]
    counts, ratings, labels, opened, rejections = [], [], [], [], []

    def expect(**values):
        def matches(state):
            return state and all(state[k] == v for k, v in values.items())
        ui = wait(lambda: ready(s), matches, f"culling controls {values}")
        if "matches" in values:
            counts.append(ui["matches"])
        return ui

    def saved(stars, color, *, record_rating=False, record_label=False, rejected=None, after_click=None):
        row, count = read_saved_mark(s, db, seed, a.as_uri(), stars, color, rejected=bool(rejected), after_click=after_click)
        if count is not None:
            counts.append(count)
        if record_rating:
            ratings.append(row["rating"])
        if record_label:
            labels.append(row["color"])
        if rejected is not None:
            rejections.append(row.get("rejected"))

    s.open_and_wait(a)
    UI["focus_test_window"](s)
    s.resize(1100, 820)
    opened.append(at(s, a))
    first = interaction(s)["window_id"]
    expect(auto=False, filter=False, matches=4, undo=False, redo=False)
    press(s, "rating-filter-1")  # unrated
    expect(filter=True, matches=2)
    press(s, "auto-0")
    expect(auto=True)
    key(s, "4")
    opened.append(at(s, b))
    # The first save has already moved the selection to B. A repeat of
    # the same physical press must not rate B or empty the unrated filter.
    check(reply(s, "key-repeat 4") == "true", "could not deliver a held rating key")
    check(reply(s, "key-up 4") == "ok", "could not release the rating key")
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

    press(s, "auto-0")
    expect(auto=False)
    press(s, "clear-filter-0")
    expect(filter=False, matches=4)
    press(s, "rating-filter-10")  # at least four
    expect(matches=3)
    press(s, "color-filter-4")  # green
    expect(matches=2)
    press(s, "rating-filter-5")  # exactly four
    expect(matches=1)
    key(s, "right")
    opened.append(at(s, a))
    for button, color, count in (("label-5", "blue", 0), ("photo_undo-0", "green", 1),
                                 ("photo_redo-0", "blue", 0)):
        press(s, button)
        saved(4, color, record_label=True, after_click=(button, count))
    press(s, "clear-filter-0")
    expect(filter=False, matches=4)
    press(s, "rating-filter-5")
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

    # A rejection removes the current item from the visible set, without
    # advancing or clearing its rating. Count changes acknowledge posted clicks.
    press(s, "clear-filter-0")
    expect(filter=False, matches=4)
    press(s, "hide-rejected-0")
    expect(filter=True, matches=4)
    key(s, "shift-x")
    expect(matches=3, undo=True, redo=False)
    saved(2, "green", rejected=True)
    press(s, "photo_undo-0")
    expect(matches=4, redo=True)
    saved(2, "green", rejected=False)
    press(s, "photo_redo-0")
    expect(matches=3, undo=True, redo=False)
    saved(2, "green", rejected=True)

    peer = next(w["id"] for w in windows if w["id"] != first)
    UI["focus_window"](s, peer)
    s.resize(1100, 820)
    expect(filter=False, matches=4)
    press(s, "hide-rejected-0")
    expect(filter=True, matches=3)
    press(s, "photo_reject-0")
    expect(matches=4)
    saved(2, "green", rejected=False)
    UI["focus_window"](s, first)
    expect(filter=True, matches=4)
    key(s, f"{MOD}-z")
    expect(undo=False, redo=False)
    wait(s.query_ui_line, lambda line: "Photo mark changed elsewhere" in line, "stale rejection blocked")
    press(s, "photo_reject-0")
    expect(matches=3, undo=True)
    saved(2, "green", rejected=True)
    return {"counts": counts, "ratings": ratings, "labels": labels, "opened": opened,
            "windows": len(windows), "rejections": rejections}


def reopen(binary, profile, photos):
    # Relaunch with the same disposable database and no cross-window snapshots.
    # The filter belongs to the window. Only the rejected mark should survive.
    a, b, _, d = photos
    with UI["IrisHarnessSession"](binary, timeout=15, profile=profile) as s:
        s.open_and_wait(a)
        UI["focus_test_window"](s)
        s.resize(1100, 820)
        at(s, a)
        wait(lambda: ready(s), lambda row: row and not row["filter"] and not row["undo"]
             and not row["redo"] and row["matches"] == 4, "fresh window history")
        press(s, "hide-rejected-0")
        ui = wait(lambda: ready(s), lambda row: row and row["filter"] and row["matches"] == 3,
                  "reloaded rejection filter")
        key(s, "right")
        after = at(s, b)
        key(s, "left")
        result = {"matches": ui["matches"], "next": after, "previous": at(s, d)}
        UI["close_last_window"](s, "photo-culling/reopen")
        return result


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
            UI["open_private_photo"](s, photo)
            UI["focus_test_window"](s)
            key(s, "i")
            wait(s.query_ui_json, lambda view: view["bounds"]["info"], "private details")
            for stroke in (f"{MOD}-z", f"{MOD}-shift-z", "shift-x", "5"):
                key(s, stroke)
            wait(s.query_ui_line, lambda text: "Annotations are unavailable" in text, "private write denial")
            hidden = interaction(s)["photo_culling"]
            UI["close_last_window"](s, "photo-culling/private")
        check(db.read_bytes() == original, "private profile was changed")
        return hidden


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--release", action="store_true", help="record a release devtools build")
    args = parser.parse_args()
    try:
        UI["require_frozen_checkout"]("test-photo-culling.py")
    except ValueError as error:
        parser.error(str(error))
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
                UI["close_all_windows"](session, "photo-culling")
            expected = {**seed, photos[0].as_uri(): marks(2, "green", rejected=True)}
            check(json.loads(db.read_text(encoding="utf-8")) == expected, "marks changed at shutdown")
            observed["reopened"] = reopen(binary, profile, photos)
            check(json.loads(db.read_text(encoding="utf-8")) == expected, "marks changed on reopen")
        observed["private_controls"] = private_controls(binary, photos[0], expected)
        observed["originals_unchanged"] = (set(album.iterdir()) == set(photos) and
                                           all(file_sha256(p) == fixtures[p.name] for p in photos))
        verify_observations(observed)
        run.passed("photo-culling", {"observations": observed, "fixtures": fixtures,
                                      "executable_sha256": executable}, executable, fixtures)
    print(json.dumps(observed, indent=2))


if __name__ == "__main__":
    main()
