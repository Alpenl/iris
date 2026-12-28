"""Offline controls only. No OS query, desktop capture, or Iris launch is needed."""

from copy import deepcopy
from pathlib import Path
import sys
import unittest
from unittest.mock import MagicMock, patch

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
import display_walk as display  # noqa: E402


def sample(card):
    return [list(display.walk.frames.SWATCHES[k]) for k in display.walk.LAYOUTS[card]]


def trial():
    home = dict(id=41, rect=[0, 0, 1920, 1080], work=[0, 0, 1920, 1040], primary=True, dpi=96)
    audience = dict(id=42, rect=[-2560, -360, 0, 1080], work=[-2560, -360, 0, 1080], primary=False, dpi=144)
    start = dict(hwnd=30, pid=17, monitor=41, dpi=96,
                 outer=[56, 48, 832, 544], client=[64, 56, 824, 536])
    console = dict(hwnd=31, pid=17, monitor=41, dpi=96,
                   outer=[392, 292, 968, 688], client=[400, 300, 960, 680])
    result = dict(platform="windows", pid=17, monitors=[home, audience], outputs=[5, 10], exit_code=0,
                  input=["gpui-key", "targeted-win32-key"], capture="owned-client-points", steps=[],
                  commit="a" * 40, dirty=False, end_commit="a" * 40, end_dirty=False)
    for i, (action, card, presenting) in enumerate(display.PLAN):
        player = dict(start, card=card)
        if presenting:
            player.update(outer=audience["rect"], client=audience["rect"], dpi=144, monitor=42)
        focus = 31 if presenting else 30
        frame = dict(action=action, window_id=1, player=player, console=console if presenting else None,
                     foreground=focus, focus=focus, active=not presenting, viewport_focus=True,
                     fullscreen=presenting, index=card, generation=[1, 1, 2, 2, 3, 3, 4, 4, 5][i],
                     render=100+i, sample_hwnd=30, samples=[sample(card), sample(card)],
                     view=[1706.7, 960] if presenting else [760, 480])
        if action == "console-escape":
            frame["previous_console_live"] = False
        result["steps"].append(deepcopy(frame))
    return result


class DisplayTests(unittest.TestCase):
    def test_two_throws_on_negative_origin_with_fractional_dpi(self):
        raw = trial()
        self.assertEqual(display.judge(raw), {"status": "passed"})
        self.assertEqual([s["action"] for s in raw["steps"]],
                         ["open", "f12", "console-right", "console-escape", "right",
                          "f12", "console-left", "console-escape", "left"])

    def test_one_pixel_console_cannot_pass_a_complete_walk(self):
        raw = trial()
        for frame in raw["steps"]:
            if console := frame["console"]:
                console.update(outer=[400, 300, 401, 301], client=[400, 300, 401, 301])
        self.assertEqual(display.judge(raw), dict(status="failed", step=2, reason="console-size"))

    def test_console_tracks_operator_dpi_and_work_area(self):
        raw = trial()
        raw["monitors"][0]["dpi"] = 120
        for frame in raw["steps"]:
            if console := frame["console"]:
                console.update(dpi=120, client=[610, 280, 1310, 755], outer=[600, 240, 1320, 765])
            else:
                frame["player"]["dpi"] = 120
                frame["view"] = [608, 384]
        self.assertEqual(display.judge(raw), {"status": "passed"})
        # 560 × 380 physical pixels would be correct only at 100%.
        raw["steps"][5]["console"].update(client=[680, 320, 1240, 700], outer=[670, 280, 1250, 710])
        self.assertEqual(display.judge(raw), dict(status="failed", step=6, reason="console-size"))

        # 480 × 320 logical work area. The taskbar occupies the top 50 physical pixels.
        raw["monitors"][0].update(rect=[0, 0, 600, 450], work=[0, 50, 600, 450])
        for frame in raw["steps"]:
            if console := frame["console"]:
                console.update(client=[30, 80, 570, 420], outer=[20, 55, 580, 430])
            else:
                frame["player"].update(client=[40, 100, 540, 400], outer=[30, 60, 550, 410])
                frame["view"] = [400, 240]
        self.assertEqual(display.judge(raw), {"status": "passed"})
        raw["steps"][2]["console"].update(client=[30, 20, 570, 360], outer=[20, 0, 580, 370])
        self.assertEqual(display.judge(raw), dict(status="failed", step=3, reason="wrong-console"))

    def test_console_minimum_and_rounding(self):
        self.assertEqual(display.console_size(dict(work=[0, 0, 440, 220], dpi=96)), [420, 200])
        self.assertEqual(display.console_size(dict(work=[0, 0, 400, 190], dpi=96)), [400, 190])
        raw = trial()
        raw["steps"][6]["console"]["client"] = [400, 300, 958, 682]
        self.assertEqual(display.judge(raw), {"status": "passed"})
        raw["steps"][6]["console"]["client"][3] = 683
        self.assertEqual(display.judge(raw), dict(status="failed", step=7, reason="console-size"))

    def test_confirmed_wrong_results_fail_at_the_affected_step(self):
        for index, reason, alter in (
            (1, "wrong-monitor", lambda s: s["player"].update(monitor=41)),
            (2, "displayed-content", lambda s: s.update(samples=[sample(0), sample(0)])),
            (5, "incomplete-fullscreen", lambda s: s["player"]["client"].__setitem__(3, 1040)),
            (5, "wrong-console", lambda s: s["console"].update(monitor=42)),
            (1, "wrong-console", lambda s: s["console"].update(outer=[400, 300, 401, 301])),
            (2, "console-size", lambda s: s["console"].update(client=[400, 300, 401, 301])),
            (5, "console-dpi", lambda s: s["console"].update(dpi=144)),
            (6, "console-replaced", lambda s: s["console"].update(hwnd=32)),
            (6, "wrong-focus", lambda s: s.update(focus=30)),
            (1, "viewport-dpi", lambda s: s.update(view=[2560, 1440])),
            (5, "viewport-dpi", lambda s: s["player"].update(dpi=96)),
            (3, "restore-bounds", lambda s: s["player"]["outer"].__setitem__(0, 96)),
            (7, "restore-bounds", lambda s: s["player"]["client"].__setitem__(1, 94)),
            (7, "console-not-closed", lambda s: s.update(console=trial()["steps"][6]["console"])),
            (3, "console-not-closed", lambda s: s.update(previous_console_live=True)),
            (8, "wrong-focus", lambda s: s.update(viewport_focus=False)),
            (8, "wrong-media", lambda s: s.update(index=1)),
            (3, "player-replaced", lambda s: s.update(window_id=2)),
            (3, "media-reloaded", lambda s: s.update(generation=3)),
        ):
            with self.subTest(reason=reason, index=index):
                raw = trial()
                alter(raw["steps"][index])
                self.assertEqual(display.judge(raw), dict(status="failed", step=index+1, reason=reason))

    def test_missing_or_misattributed_evidence_cannot_be_a_pass_or_a_counterexample(self):
        for alter in (
            lambda d: d["monitors"].pop(),
            lambda d: d["monitors"][0].pop("work"),
            lambda d: d["monitors"][0].update(work=[-1, 0, 1920, 1080]),
            lambda d: d["monitors"][0].update(work=[0, 0, 159, 1080]),
            lambda d: d["monitors"][1].update(id=41),
            lambda d: d["monitors"][1].update(rect=[50, 30, 1850, 1040]),
            lambda d: d.update(outputs=[5, 17]),
            lambda d: d.update(exit_code=1),
            lambda d: d.update(platform="macos"),
            lambda d: d.update(capture="own-window"),
            lambda d: d["steps"].pop(),
            lambda d: d["steps"].pop(4),
            lambda d: d["steps"][1].update(sample_hwnd=31),
            lambda d: d["steps"][1]["player"].update(pid=18),
            lambda d: d["steps"][2]["player"].update(monitor=None),
            lambda d: d["steps"][3]["player"].update(dpi=0),
            lambda d: d["steps"][2]["console"].update(pid=18),
            lambda d: d["steps"][2].update(generation=1),
            lambda d: d["steps"][4].update(render=103),
            lambda d: d["steps"][5].update(samples=[sample(1), sample(2)]),
            lambda d: d["steps"][7].update(samples=[sample(1)]),
        ):
            raw = trial()
            alter(raw)
            with self.assertRaises(display.Missing):
                display.judge(raw)

    def test_capture_preconditions_run_before_desktop_queries(self):
        with patch.object(display, "Desktop") as windows:
            for platform, consent, reason in (("darwin", True, "unsupported-platform"),
                                              ("win32", False, "desktop-permission-required")):
                with patch.object(display.sys, "platform", platform):
                    result = display.collect(Path(__file__), allow_desktop_capture=consent)
                self.assertEqual((result["status"], result["reason"]), ("skipped", reason))
            windows.assert_not_called()

    def test_source_must_remain_traceable_and_clean_through_shutdown(self):
        raw = trial()
        clean, unknown, dirty = ("a" * 40, False), (None, None), ("a" * 40, True)
        self.enterContext(patch.object(display.sys, "platform", "win32"))
        self.enterContext(patch.object(display.evidence, "host", return_value=("windows", "x86_64")))
        self.enterContext(patch.object(display.runpy, "run_path", return_value={"windows": lambda: None}))
        desktop = self.enterContext(patch.object(display, "Desktop"))
        desktop.return_value.displays.return_value = raw["monitors"], raw["outputs"]

        def complete(_, __, result):
            result.update(steps=raw["steps"], pid=17, exit_code=0)

        for states in ([unknown], [dirty], [clean, unknown], [clean, dirty], [clean, ("b" * 40, False)]):
            with (patch.object(display.evidence, "source_state", side_effect=states),
                  patch.object(display, "play", side_effect=complete) as launch):
                result = display.collect(Path(__file__), allow_desktop_capture=True)
                self.assertEqual(result["status"], "skipped")
                self.assertEqual(result["reason"], "need-clean-source" if len(states) == 1 else "source-changed")
                self.assertEqual(launch.call_count, len(states) - 1)

    def test_console_messages_never_redirect_to_new_target(self):
        desktop = object.__new__(display.Desktop)
        desktop.user = MagicMock()
        desktop.user.MapVirtualKeyW.return_value = 1
        desktop.owner = MagicMock(return_value=17)
        first = trial()["steps"][1]
        desktop.windows = MagicMock(side_effect=[first, dict(first, focus=30)])
        with self.assertRaises(display.Missing):
            desktop.console_key(MagicMock(pid=17), 31, "console-right")
        desktop.user.PostMessageW.assert_called_once()
        self.assertEqual(desktop.user.PostMessageW.call_args.args[0].value, 31)
        desktop.windows = MagicMock(return_value=first)
        desktop.user.PostMessageW.return_value = False
        with self.assertRaisesRegex(display.Missing, "console-input-unavailable"):
            desktop.console_key(MagicMock(pid=17), 31, "console-right")

    def test_obscured_point_discards_the_entire_read_and_releases_the_dc(self):
        desktop = object.__new__(display.Desktop)
        desktop.gdi, desktop.user = MagicMock(), MagicMock()
        desktop.hit = MagicMock(side_effect=[True, False])
        frame = trial()["steps"][1]
        self.assertIsNone(desktop.pixels(MagicMock(pid=17), frame["player"], [0, 0, *frame["view"]], frame["view"]))
        desktop.gdi.GetPixel.assert_called_once()
        desktop.user.ReleaseDC.assert_called_once()

    def test_isolated_profile_and_clean_shutdown_are_required(self):
        raw, session = trial(), MagicMock()
        expected = raw["steps"]
        raw["steps"] = []
        session.proc.pid = raw["pid"]
        session.proc.wait.return_value = 1
        session.__enter__.return_value = session
        profiles = []

        def launch(_, *, profile):
            path = Path(profile.name)
            profiles.append(path)
            settings = (path / "settings.conf").read_text()
            self.assertIn("privacy_mode=true", settings)
            self.assertIn("auto_update=off", settings)
            self.assertEqual(len(list((path / "album").glob("*.png"))), 3)
            return session

        desktop = MagicMock()
        desktop.windows.side_effect = expected
        with (patch.dict(display.walk.UI, IrisHarnessSession=launch, focus_test_window=MagicMock()),
              patch.object(display.walk, "reply"), patch.object(display, "observe", side_effect=expected)):
            display.play(None, desktop, raw)
        self.assertFalse(profiles[0].exists())
        with self.assertRaisesRegex(display.Missing, "incomplete-run"):
            display.judge(raw)


if __name__ == "__main__":
    unittest.main()
