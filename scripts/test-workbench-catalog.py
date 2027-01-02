#!/usr/bin/env python3
"""Real-window catalog regression with disposable settings and muted synthetic media."""
import argparse
import json
from pathlib import Path
import runpy
import tempfile
import time

ui = runpy.run_path(str(Path(__file__).with_name("test-window-interactions.py")))
reply, wait, check = ui["reply"], ui["wait"], ui["check"]


# Search term -> (last episode, number of seasons returned before any refresh).
SERIES = {1: (398, 16), 2: (1000, 16), 3: (1, 16), 4: (30, 16), 5: (31, 16),
          6: (100, 16), 7: (101, 16), 17: (12, 1), 18: (12, 2), 20: (101, 0)}


def verify_season_jump_did_not_autoplay(page, catalog_state, interaction_state, expected_jump, expected_generation):
    check(
        page == "series" and interaction_state["committed_generation"] == expected_generation,
        "season jump autoplayed",
    )
    check(catalog_state["jump"] == expected_jump, "wrong target in season two")


def exercise(binary, package, locale, width, output, advance, season=None):
    profile = tempfile.TemporaryDirectory(prefix="iris-series-")
    with profile as folder:
        (Path(folder) / "settings.conf").write_text(
            f"locale={locale}\nmuted=true\nvolume=0\naudio_device=null\nauto_update=off\n"
            f"on_eof={'next' if advance else 'pause'}\n", encoding="utf-8")
        with ui["IrisHarnessSession"](binary, profile=profile) as session:
            def state():
                return json.loads(reply(session, "workbench-subtitle"))

            def interaction():
                return json.loads(reply(session, "interaction"))

            def catalog():
                return json.loads(reply(session, "workbench-catalog"))

            def loaded(count, seasons):
                wait(catalog, lambda c: c["ready"] and c["entries"] == count and
                     c["seasons"] == seasons, f"{count} entries, {seasons} seasons", timeout=18)

            def button(page, key):
                def read():
                    current = state()
                    if current["page"] == page:
                        return next((b["bounds"] for b in current["buttons"]
                                     if b["id"] == key and b["bounds"] and not b["disabled"]), None)
                # Page identity changes before prepaint publishes the new button bounds.
                wait(read, bool, f"{page}/{key}", timeout=24)
                time.sleep(.28)
                return wait(read, bool, f"{page}/{key} after prepaint")

            def capture(name):
                if output:
                    time.sleep(.15)
                    check(session.snap(output / f"{locale}-{width}-{name}.png"), f"capture {name}")

            def point(x, y):
                reply(session, f"click {x:.1f} {y:.1f}")

            def type_field(x, y, text):
                point(x, y)
                wait(interaction, lambda s: s["form_focus"] and s["focused_form"], "editable field", timeout=12)
                for key in text:
                    ui["key"](session, key)
                ui["key"](session, "enter")

            ui["show_test_window"](session)
            size = session.resize(width, 720)["window"]
            check(abs(size["w"] - width) <= 2, f"requested width {width}, got {size}")
            session.install_dev_plugin(package, expected_plugin_id="example.virtual-audio")
            reply(session, "workbench open example.virtual-audio")
            wait(lambda: reply(session, "workbench"), lambda s: s == "- true 1", "consent")
            ui["key"](session, "enter")
            home = button("home", "poster")
            check(not any(b["id"] == "resume" for b in state()["buttons"]), "empty history")
            capture("home")
            # The search field is above the title of the fixed grid.
            type_field(home["x"] + 42, home["y"] - 54, str(season or (7 if advance else 1)))
            poster = button("catalog", "poster")
            capture("search")
            ui["click"](session, poster)
            back = button("series", "back")
            selected = season or (7 if advance else 1)
            count, siblings = SERIES[selected]
            loaded(count - int(selected == 1), siblings)  # First season omits episode 57.
            picker = siblings > 1
            capture("details")
            left, top = back["x"] + 32, back["y"]
            if season is not None:
                if count > 100:
                    type_field(left, top + (207 if picker else 171), str(count))
                    check(not interaction()["media_ready"], "jump autoplayed")
                    capture("position")
                    if season == 20:
                        # Release metadata after a manual jump. The same visit must
                        # retain the segment and jump, including the second Enter.
                        ui["click"](session, button("series", "favorite"))
                        loaded(count, 3)
                        check(catalog()["jump"] == count, "late seasons reset the selected episode")
                        capture("related")
                        point(left, top + 207)
                    ui["key"](session, "enter")
                else:
                    point(left, top + (177 if picker else 151))
                button("player", "back")
                wait(interaction, lambda s: s["media_ready"], "selected episode")
                session.pause_playback()
                reply(session, "workbench exit")
                wait(state, lambda s: s["active_workbench"] is None, "native player")
                if not session.query_ui_json()["directory_open"]:
                    ui["key"](session, "tab")
                reply(session, "sidebar playlist")
                wait(session.query_ui_json, lambda s: s["directory_open"], "playlist sidebar")
                played = count if count > 100 else 1
                segments = (count + 29) // 30 if count > 30 else 0
                wait(catalog, lambda c: c["playing"] == played and c["segments"] == segments,
                     f"sidebar episode {played} across {segments} segments")
                capture("sidebar")
                result = {"locale": locale, "window": size, "season": season, "episodes": count,
                          "played": played, "segments": segments}
                ui["close_last_window"](session, f"workbench-catalog/{locale}-{width}-season-{season}")
                return result
            if advance:
                # Season 7 spans both the sidebar and workbench segment boundaries.
                number = 30 if advance == "sidebar" else 100
                type_field(left, top + 207, str(number))
                check(state()["page"] == "series" and not interaction()["media_ready"], "jump played")
                ui["key"](session, "enter")
                player_back = button("player", "back")
                first = wait(interaction, lambda s: s["media_ready"], f"episode {number}")
                if advance == "sidebar":
                    reply(session, "workbench exit")
                    wait(state, lambda s: s["active_workbench"] is None, "native player")
                    if not session.query_ui_json()["directory_open"]:
                        ui["key"](session, "tab")
                    reply(session, "sidebar playlist")
                else:
                    ui["click"](session, player_back)
                    button("series", "back")
                capture("before-eof")
                wait(interaction, lambda s: s["media_ready"] and
                     s["committed_generation"] > first["committed_generation"], "auto-advance")
                session.pause_playback()
                if advance == "sidebar":
                    check(session.query_ui_json()["directory_open"], "auto-advance closed sidebar")
                else:
                    check(state()["page"] == "series", "auto-advance left the episode grid")
                check(catalog()["playing"] == number + 1, "wrong successor")
                capture("after-eof")
                result = {"locale": locale, "window": size, "auto_advance": [number, number + 1]}
                ui["close_last_window"](session, f"workbench-catalog/{locale}-{width}-advance-{advance}")
                return result
            type_field(left, top + 207, "57")
            check(state()["page"] == "series" and not interaction()["media_ready"], "missing episode")
            capture("missing")
            ui["key"](session, ui["MOD"] + "-a")
            for key in "398":
                ui["key"](session, key)
            ui["key"](session, "enter")
            check(state()["page"] == "series" and not interaction()["media_ready"], "first Enter played")
            check(catalog()["jump"] == 398, "wrong target after missing episode")
            capture("jump")
            ui["key"](session, "enter")
            player_back = button("player", "back")
            first = wait(interaction, lambda s: s["media_ready"], "episode playback")
            session.pause_playback()
            capture("playing")
            ui["click"](session, player_back)
            back = button("series", "back")
            point(left, back["y"] + 138)
            time.sleep(.3)
            capture("picker")
            point(left, back["y"] + 194)
            loaded(1000, 16)
            capture("season")
            current = interaction()
            check(current["media_ready"] and current["committed_generation"] == first["committed_generation"],
                  "browsing changed playback")
            type_field(left, back["y"] + 207, "1000")
            verify_season_jump_did_not_autoplay(
                state()["page"], catalog(), interaction(), 1000, first["committed_generation"]
            )
            capture("thousand")
            ui["key"](session, "enter")
            player_back = button("player", "back")
            second = wait(interaction, lambda s: s["media_ready"] and
                 s["committed_generation"] > first["committed_generation"], "episode 1000 playback")
            ui["click"](session, player_back)
            ui["click"](session, button("series", "back"))
            button("catalog", "poster")
            capture("returned")
            ui["click"](session, button("catalog", "back"))
            resume = button("home", "resume")
            posters = [b["bounds"] for b in state()["buttons"]
                       if b["id"] == "poster" and b["bounds"]]
            check(posters and all(rect["y"] + rect["h"] <= resume["y"] for rect in posters),
                  f"overlapping fixed sections {posters}, {resume}")
            capture("history")
            ui["click"](session, resume)
            button("player", "back")
            wait(interaction, lambda s: s["media_ready"] and
                 s["committed_generation"] > second["committed_generation"], "resume playback")
            capture("resumed")
            result = {"locale": locale, "window": size, "poster_width": home["w"],
                      "playback": [398, 1000], "returned": "home", "resumed": True}
            ui["close_last_window"](session, f"workbench-catalog/{locale}-{width}")
            return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, type=Path)
    parser.add_argument("--package", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--screenshots", action="store_true")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--season", type=int, action="append", choices=SERIES,
                       help="Open one series and check the native sidebar after playback")
    modes.add_argument("--advance", choices=["workbench", "sidebar"], help="Test automatic playback across a segment boundary")
    parser.add_argument("--width", type=int, action="append")
    parser.add_argument("--locale", choices=["zh-hans", "en"], action="append")
    args = parser.parse_args()
    try:
        ui["require_frozen_checkout"]("test-workbench-catalog.py")
    except ValueError as error:
        parser.error(str(error))
    out = args.output.resolve()
    out.mkdir(exist_ok=True, parents=True)
    cases = []
    for locale in args.locale or ["zh-hans", "en"]:
        for width in args.width or [1280, 824, 560]:
            for season in args.season or [None]:
                print(f"Checking {locale} {width} season={season}", flush=True)
                folder = out / f"season-{season}" if season else out
                folder.mkdir(exist_ok=True)
                cases.append(exercise(args.bin.resolve(), args.package.resolve(), locale, width,
                                      folder if args.screenshots else None, args.advance, season))
                (out / "results.json").write_text(json.dumps(cases, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
