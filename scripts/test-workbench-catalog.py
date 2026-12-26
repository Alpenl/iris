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


def exercise(binary, package, locale, width, output, advance):
    profile = tempfile.TemporaryDirectory(prefix="iris-series-")
    with profile as folder:
        (Path(folder) / "settings.conf").write_text(
            f"locale={locale}\nmuted=true\nvolume=0\nauto_update=off\n"
            f"on_eof={'next' if advance else 'pause'}\n", encoding="utf-8")
        with ui["IrisHarnessSession"](binary, profile=profile) as session:
            def state():
                return json.loads(reply(session, "workbench-subtitle"))

            def interaction():
                return json.loads(reply(session, "interaction"))

            def button(page, key):
                def read():
                    current = state()
                    if current["page"] == page:
                        return next((b["bounds"] for b in current["buttons"]
                                     if b["id"] == key and b["bounds"] and not b["disabled"]), None)
                # Page identity changes before prepaint publishes the new button bounds.
                wait(read, bool, f"{page}/{key}", timeout=12)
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
                wait(interaction, lambda s: s["form_focus"] and s["focused_form"], "editable field")
                for key in text:
                    ui["key"](session, key)
                ui["key"](session, "enter")

            ui["focus_test_window"](session)
            size = session.resize(width, 720)["window"]
            check(abs(size["w"] - width) <= 2, f"requested width {width}, got {size}")
            session.install_dev_plugin(package, expected_plugin_id="example.virtual-audio")
            reply(session, "workbench open example.virtual-audio")
            wait(lambda: reply(session, "workbench"), lambda s: s == "- true 1", "consent")
            ui["key"](session, "enter")
            home = button("home", "poster")
            capture("home")
            # The search field is above the title of the fixed grid.
            type_field(home["x"] + 42, home["y"] - 54, "7" if advance else "1")
            poster = button("catalog", "poster")
            capture("search")
            ui["click"](session, poster)
            back = button("series", "back")
            # Wait for the multipage directory before using its picker.
            time.sleep(1.2)
            capture("details")
            left, top = back["x"] + 32, back["y"]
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
                capture("after-eof")
                return {"locale": locale, "window": size, "auto_advance": [number, number + 1]}
            type_field(left, top + 207, "57")
            check(state()["page"] == "series" and not interaction()["media_ready"], "missing episode")
            capture("missing")
            ui["key"](session, ui["MOD"] + "-a")
            for key in "398":
                ui["key"](session, key)
            ui["key"](session, "enter")
            check(state()["page"] == "series" and not interaction()["media_ready"], "first Enter played")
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
            time.sleep(1.3)
            capture("season")
            current = interaction()
            check(current["media_ready"] and current["committed_generation"] == first["committed_generation"],
                  "browsing changed playback")
            type_field(left, back["y"] + 207, "1000")
            check(state()["page"] == "series", "season jump autoplayed")
            capture("thousand")
            ui["key"](session, "enter")
            player_back = button("player", "back")
            wait(interaction, lambda s: s["media_ready"] and
                 s["committed_generation"] > first["committed_generation"], "episode 1000 playback")
            ui["click"](session, player_back)
            ui["click"](session, button("series", "back"))
            button("catalog", "poster")
            capture("returned")
            return {"locale": locale, "window": size, "poster_width": home["w"],
                    "playback": [398, 1000], "returned": "catalog"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, type=Path)
    parser.add_argument("--package", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--screenshots", action="store_true")
    parser.add_argument("--advance", choices=["workbench", "sidebar"], help="Test automatic playback across a segment boundary")
    parser.add_argument("--width", type=int, action="append")
    parser.add_argument("--locale", choices=["zh-hans", "en"], action="append")
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(exist_ok=True, parents=True)
    cases = []
    for locale in args.locale or ["zh-hans", "en"]:
        for width in args.width or [1280, 824, 560]:
            print(f"Checking {locale} {width}", flush=True)
            cases.append(exercise(args.bin.resolve(), args.package.resolve(), locale, width,
                                  out if args.screenshots else None, args.advance))
            (out / "results.json").write_text(json.dumps(cases, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
