"""Offline tests for the walk generator, pixel oracle, reduction and publication."""
from copy import deepcopy
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import MagicMock, call, patch

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
import behavior_walk as walk  # noqa: E402
import run_evidence as evidence  # noqa: E402
from plugin_ui_codecs import decode_png  # noqa: E402


def sample(index):
    return [list(walk.frames.SWATCHES[key]) for key in walk.LAYOUTS[index]]


def trial(steps):
    result = dict(steps=steps, frames=[], exit_code=0)
    generation = 0
    for action, target in zip(steps, walk.targets(steps), strict=True):
        if action not in ("guard", "resume", "open-guard"):
            generation += 1
        result["frames"].append(dict(
            window_id=11 if target == 3 else 22, generation=1 if target == 3 else generation,
            index=0 if target == 3 else target, capture="own-window-sck", visibility="visible",
            active=True, viewport_focus=True, samples=[sample(target)]))
    return result


def with_inputs(data):
    return dict(data, fixtures={name: str(i) * 64 for i, name in enumerate(walk.NAMES)},
                executable_sha256="a" * 64)


class WalkTests(unittest.TestCase):
    def test_each_seed_covers_the_same_edges_and_restores_after_a_peer_visit(self):
        plans = set()
        for seed in range(64):
            steps = walk.schedule(seed)
            self.assertEqual(steps, walk.schedule(seed))
            plans.add(tuple(steps))
            expected = walk.targets(steps)
            self.assertEqual(expected[:2], [3, 1])
            self.assertEqual(expected[-1], 1)
            self.assertEqual(steps[-2:], ["guard", "resume"])
            self.assertEqual(steps.count("guard"), 3)
            self.assertEqual(steps.count("resume"), 3)
            for route in ({"left", "right"}, {"click-0", "click-1", "click-2"}):
                self.assertEqual({(expected[i-1], expected[i]) for i, s in enumerate(steps) if s in route},
                                 {(1, 0), (0, 1), (1, 2), (2, 1)})
            control = walk.targets(walk.swapped(steps))
            self.assertEqual(set([expected[2], control[2]]), {0, 2})
            raw = with_inputs(walk.exercise(seed, "macos", trial))
            self.assertEqual(raw["status"], "passed")
            self.assertEqual(raw["control"]["check"], "displayed-content")
            walk.verify_observations(raw, "macos")
        self.assertGreater(len(plans), 8)

    def test_final_peer_visit_is_required_even_after_a_successful_round_trip(self):
        raw = with_inputs(walk.exercise(17, "macos", trial))
        primary = raw["trials"][0]
        last_turn = max(i for i, action in enumerate(primary["steps"]) if action not in ("guard", "resume"))
        for key in ("steps", "frames"):
            del primary[key][last_turn + 1:]
        with self.assertRaises(ValueError):
            walk.verify_observations(raw, "macos")

    def test_matching_pixels_do_not_hide_a_wrong_index_or_an_unrequested_reload(self):
        session = MagicMock()
        session.__enter__.return_value = session
        session.proc.wait.return_value = 0
        self.enterContext(patch.dict(walk.UI, IrisHarnessSession=lambda *a, **kw: session,
                                     focus_test_window=lambda _: None))
        steps = walk.schedule(17)
        for action, change, check, expected, actual in (
            ("click-1", dict(index=2), "committed-index", 1, 2),
            ("guard", dict(generation=2), "media-reloaded", 1, 2),
        ):
            frames = trial(steps)["frames"]
            end = steps.index(action) + 1
            frames[end - 1].update(change)
            with (self.subTest(action=action), patch.object(walk, "dispatch", return_value=(11, 0)) as dispatch,
                  patch.object(walk, "visible", side_effect=frames)):
                observed = walk.play(None, [], steps)
                self.assertEqual(dispatch.call_count, end)
                self.assertEqual(observed["frames"], frames[:end])
                fault = walk.judge(steps, observed, "macos")
                self.assertEqual((fault["check"], fault["expected"], fault["actual"]), (check, expected, actual))

    def test_stale_resume_cannot_confirm_a_wrong_picture(self):
        steps = walk.schedule(17)
        result = trial(steps)
        result["frames"] = result["frames"][:steps.index("resume") + 1]
        result["frames"][-1].update(generation=1, samples=[sample(0), sample(0)])
        with self.assertRaises(ValueError):
            walk.judge(steps, result, "macos")

    def test_independent_png_and_unknown_pixels(self):
        folder = Path(self.enterContext(tempfile.TemporaryDirectory()))
        for i, path in enumerate(walk.fixtures(folder)):
            image = decode_png(path.read_bytes())
            colors = walk.frames.quadrants(image, (0, 0, 960, 640), 960)
            self.assertEqual(walk.identify([list(colors[k]) for k in walk.frames.CORNERS]), i)
        self.assertIsNone(walk.identify([[0, 0, 0]] * 4))
        for bad in ([], [None] * 4, [[True, 1, 2]] * 4):
            with self.assertRaises(ValueError):
                walk.identify(bad)

    def test_capture_ignores_a_transient_previous_frame_and_confirms_a_real_mismatch(self):
        folder = Path(self.enterContext(tempfile.TemporaryDirectory()))
        paths = walk.fixtures(folder)
        session = MagicMock(private_dir=folder)
        state = dict(photo_generation=5, window_id=11, active=True, viewport_focus=True,
                     privacy=True, media_ready=True, photo_native=True, photo_upgrading=False,
                     photo_viewport_scene=[5, True], photo_ready_index=1,
                     photo_committed_index=1, photo_target_index=1)
        line = "video_rect=Some([0, 0, 960, 640]) dock=None win=(960,640) capture=own-window visibility=visible"
        self.enterContext(patch.object(walk, "interaction", return_value=state))
        self.enterContext(patch.object(walk, "reply", return_value=line))
        sequence = iter([0, 1, 0, 0, 1, 1])

        def snap(path):
            self.assertFalse(path.exists())
            path.write_bytes(paths[next(sequence)].read_bytes())
            return True

        session.snap.side_effect = snap
        self.assertEqual(walk.visible(session, 11, 4, 1)["samples"], [sample(1)])
        self.assertEqual(walk.visible(session, 11, 4, 1)["samples"], [sample(0), sample(0)])
        unsettled = dict(state, photo_ready_index=2, photo_committed_index=2, photo_target_index=2)
        with patch.object(walk, "interaction", side_effect=[unsettled, state, state, state]):
            self.assertEqual(walk.visible(session, 11, 4, 1)["index"], 1)

    def test_click_reacquires_the_moving_strip_and_waits_for_hover_paint(self):
        session, click = MagicMock(), MagicMock()
        layout = dict(dock_visible=True, bounds={"dock": {"y": 500}}, window={"w": 840, "h": 580})
        session.query_ui_json.side_effect = [dict(renders=1, dock_visible=False)] + [
            dict(layout, renders=n) for n in (2, 2, 2, 3, 3, 4)]
        strip = dict(x=300, y=400, w=180, h=48)
        state = dict(window_id=22, active=True, viewport_focus=True, privacy=True,
                     photo_generation=5, photo_viewport_scene=[5, True], filmstrip=strip)
        obscured = dict(state, filmstrip=dict(strip, y=490))
        moved = dict(state, filmstrip=dict(strip, x=330))
        with (patch.dict(walk.UI, click=click), patch.object(walk.UI["time"], "sleep"),
              patch.object(walk, "interaction", side_effect=[
                  dict(state, active=False), state, dict(state, filmstrip=None), obscured, state, moved, moved, moved])):
            self.assertEqual(walk.dispatch(session, {False: 22}, [], "click-2", 2), (22, 5))
        session.reveal_dock.assert_called_once_with(after_render=1)
        self.assertEqual(session.move_mouse.call_args_list, [call(450, 424), call(480, 424)])
        self.assertEqual(session.query_ui_json.call_count, 7)
        click.assert_called_once_with(session, dict(strip, x=450, w=60))

    def test_no_click_without_a_fresh_paint_in_the_same_player(self):
        state = dict(window_id=22, active=True, viewport_focus=True, privacy=True,
                     photo_generation=5, photo_viewport_scene=[5, True],
                     filmstrip=dict(x=330, y=400, w=180, h=48))
        layout = dict(renders=5, dock_visible=True, bounds={"dock": {"y": 500}}, window={"w": 840, "h": 580})
        for last, error in ((state, TimeoutError), (dict(state, window_id=11), RuntimeError),
                            (dict(state, photo_generation=6), RuntimeError)):
            session, click = MagicMock(), MagicMock()
            session.query_ui_json.return_value = layout
            with (patch.dict(walk.UI, click=click), patch.object(walk.UI["time"], "sleep"),
                  patch.object(walk.UI["time"], "monotonic", side_effect=[0, 0, 0, 6]),
                  patch.object(walk, "interaction", side_effect=[state, state, last]),
                  self.assertRaises(error)):
                walk.dispatch(session, {False: 22}, [], "click-0", 0)
            session.move_mouse.assert_called_once_with(360, 424)
            click.assert_not_called()

    def test_expired_observation_stops_the_walk_without_reclassifying_other_errors(self):
        session = MagicMock(private_dir=Path(self.enterContext(tempfile.TemporaryDirectory())))
        session.__enter__.return_value = session
        stale = dict(window_id=11, active=True, viewport_focus=True, privacy=True, photo_generation=4,
                     media_ready=True, photo_native=True, photo_upgrading=False)
        self.enterContext(patch.dict(walk.UI, IrisHarnessSession=lambda *a, **kw: session,
                                     focus_test_window=lambda _: None))
        for result, reason in ((stale, "timeout"), (AssertionError("private"), "run-failed"),
                               (FileNotFoundError("private"), "missing-input")):
            with (patch.object(walk, "dispatch", return_value=(11, 4)) as dispatch,
                  patch.object(walk, "interaction", side_effect=[result]),
                  patch.object(walk.UI["time"], "monotonic", side_effect=[0, 12])):
                raw = with_inputs(walk.exercise(0, "macos", lambda steps: walk.play(None, [], steps)))
            self.assertEqual((raw["status"], raw["reason"]), ("skipped", reason))
            self.assertEqual(raw["trials"][0]["stage"], "observe")
            self.assertNotIn("private", str(raw))
            dispatch.assert_called_once()
            session.send.assert_not_called()
            session.snap.assert_not_called()
            walk.verify_observations(raw, "macos")

    def test_play_uses_clean_profiles_and_requires_process_exit(self):
        profiles = []
        session = MagicMock()
        session.__enter__.return_value = session
        session.proc.wait.side_effect = [0, 1]

        def launch(binary, *, profile):
            directory = Path(profile.name)
            self.assertEqual([p.name for p in directory.iterdir()], ["settings.conf"])
            settings = (directory / "settings.conf").read_text()
            self.assertIn("privacy_mode=true", settings)
            self.assertIn("auto_update=off", settings)
            profiles.append(directory)
            return session

        self.enterContext(patch.dict(walk.UI, IrisHarnessSession=launch, focus_test_window=lambda _: None))
        self.enterContext(patch.object(walk, "dispatch", return_value=(11, 0)))
        self.enterContext(patch.object(walk, "visible", return_value=trial(["open-guard"])["frames"][0]))
        self.assertEqual(walk.play(None, [], ["open-guard"])["exit_code"], 0)
        self.assertEqual(walk.play(None, [], ["open-guard"])["reason"], "process-failed")
        self.assertNotEqual(*profiles)
        self.assertFalse(any(p.exists() for p in profiles))

    def test_offline_check_rejects_bad_frames_with_plausible_metadata(self):
        raw = with_inputs(walk.exercise(6, "macos", trial))
        for change in (
            lambda d: d.update(seed=next(i for i in range(10) if walk.schedule(i) != walk.schedule(6))),
            lambda d: d.update(control=None),
            lambda d: d["trials"].pop(),
            lambda d: d["trials"][1].update(steps=walk.schedule(6)[:3]),
            lambda d: d["trials"][1].update(exit_code=1),
            lambda d: d["trials"][1].update(reason="timeout"),
            lambda d: d["trials"][0].update(frames=[]),
            lambda d: d["trials"][0]["frames"][2].update(samples=[sample(1)]),
            lambda d: d["trials"][0]["frames"][2].update(generation=1),
            lambda d: d["trials"][0]["frames"][5].update(capture="desktop-rectangle"),
            lambda d: d["trials"][0]["frames"][6].update(window_id=22),
            lambda d: d["trials"][0]["frames"][6].update(samples=[sample(1)]),
            lambda d: d["trials"][0]["frames"][7].update(viewport_focus=False),
            lambda d: d["trials"][0]["frames"][8].update(index=False),
            lambda d: d["trials"][0]["frames"][-1].update(samples=[]),
        ):
            altered = deepcopy(raw)
            change(altered)
            with self.assertRaises(ValueError):
                walk.verify_observations(altered, "macos")

    def test_same_page_and_inconclusive_control_do_not_pass(self):
        def no_change(steps):
            attempt = trial(steps)
            attempt["frames"] = attempt["frames"][:3]
            attempt["frames"][-1].update(samples=[sample(1), sample(1)])
            return attempt

        data = with_inputs(walk.exercise(5, "macos", no_change))
        self.assertEqual(data["status"], "failed")
        self.assertEqual(data["shortest"], walk.schedule(5)[:3])
        self.assertEqual(data["failure"]["actual"], 1)
        walk.verify_observations(data, "macos")
        for reason in ("timeout", "missing-input", "process-failed", "run-failed"):
            def interrupted(steps):
                result = trial(steps)
                if len(steps) == 3:
                    result.update(reason=reason, stage="observe", exit_code=None)
                return result
            skipped = with_inputs(walk.exercise(5, "macos", interrupted))
            self.assertEqual(skipped["status"], "skipped")
            self.assertNotIn("control", skipped)
            walk.verify_observations(skipped, "macos")

    def test_only_equivalent_reproductions_are_accepted_within_budget(self):
        steps = walk.schedule(0)
        intended = steps[:10]

        def faulty(actions):
            attempt = trial(actions)
            attempt["frames"] = attempt["frames"][:len(intended)]
            final = attempt["frames"][-1]
            if actions == steps or actions == intended or ("resume" in actions and len(actions) < len(intended)):
                final.update(samples=[sample(3), sample(3)])
            elif len(actions) == 4:
                attempt.update(reason="timeout", stage="observe", exit_code=None)
            else:
                final.update(samples=[sample(0), sample(0)])
            return attempt

        data = with_inputs(walk.exercise(0, "macos", faulty))
        self.assertEqual(data["status"], "failed")
        shortest = data["shortest"]
        # Both orders (right, visit, click) and (visit, click, click) are
        # equivalent witnesses. Neither can omit the visit or one turn.
        self.assertEqual(len(shortest), 6)
        self.assertIn("guard", shortest)
        self.assertIn("resume", shortest)
        self.assertEqual(shortest[-1], intended[-1])
        self.assertEqual(walk.targets(shortest)[-2:], walk.targets(intended)[-2:])
        self.assertLessEqual(len(data["trials"]) - 1, walk.MAX_REPLAYS)
        walk.verify_observations(data, "macos")
        data["shortest"] = walk.SETUP
        with self.assertRaises(ValueError):
            walk.verify_observations(data, "macos")

        def flaky(actions):
            return faulty(actions) if len(actions) == len(steps) else trial(actions)

        data = walk.exercise(0, "macos", flaky)
        self.assertEqual(data["status"], "failed")
        self.assertIsNone(data["shortest"])
        self.assertEqual(len(data["trials"]), 2)

    def test_earlier_identical_turn_does_not_confirm_the_original_failure(self):
        # Seed 17 moves from A to B with the right key at steps 6 and 16.
        def faulty(steps):
            result = trial(steps)
            if len(steps) in (18, 16):
                stop = 16 if len(steps) == 18 else 6
                result["frames"] = result["frames"][:stop]
                result["frames"][-1].update(samples=[sample(0), sample(0)])
            return result

        data = with_inputs(walk.exercise(17, "macos", faulty))
        self.assertEqual(data["status"], "failed")
        self.assertEqual(data["failure"], dict(check="displayed-content", before=0, action="right",
                                                expected=1, actual=0))
        self.assertIsNone(data["shortest"])
        self.assertEqual([len(t["frames"]) for t in data["trials"]], [16, 6])
        walk.verify_observations(data, "macos")
        with self.assertRaises(ValueError):
            walk.verify_observations(dict(data, shortest=walk.schedule(17)[:6]), "macos")

    def test_collect_isolates_capture_and_binds_result(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        output, binary = root / "walk.json", root / "iris"
        self.enterContext(patch.object(evidence, "source_state", return_value=("b" * 40, False)))
        self.enterContext(patch.dict(evidence.os.environ, GITHUB_ACTIONS="false"))
        play = self.enterContext(patch.object(walk, "play", side_effect=lambda binary, paths, actions: trial(actions)))
        with patch.object(evidence, "host", return_value=("windows", "x86_64")):
            self.assertEqual(walk.collect(binary, output, 0)["reason"], "missing-input")
            binary.write_bytes(b"synthetic")
            self.assertEqual(walk.collect(binary, output, 0)["reason"], "desktop-permission-required")
            play.assert_not_called()
            record, data = evidence.load_evidence(output, walk.KIND)
            self.assertEqual(record["status"], "skipped")
            walk.verify_observations(data, "windows")
        with patch.object(evidence, "host", return_value=("macos", "arm64")):
            walk.collect(binary, output, 1)
            record, data = evidence.load_evidence(output, walk.KIND)
            self.assertEqual(record["status"], "passed")
            self.assertEqual(record["executable_sha256"], evidence.file_sha256(binary))
            self.assertNotIn(str(root), output.read_text())
            walk.verify_observations(data, "macos")
            with self.assertRaises(ValueError):
                walk.collect(binary, binary, 1)
            self.assertEqual(binary.read_bytes(), b"synthetic")


if __name__ == "__main__":
    unittest.main()
