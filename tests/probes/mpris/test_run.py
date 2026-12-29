"""Offline rejection cases. Never launch a player, desktop or bus."""

import math
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

import run


def properties(status="Playing"):
    return [
        ("CanControl", (b"b", True)), ("CanPlay", (b"b", True)), ("CanPause", (b"b", True)),
        ("CanSeek", (b"b", False)), ("CanGoNext", (b"b", False)), ("CanGoPrevious", (b"b", False)),
        ("PlaybackStatus", (b"s", status)),
        ("Metadata", (b"a{sv}", (
            ("xesam:title", (b"s", "Iris Next")),
            ("mpris:trackid", (b"o", "/org/mpris/MediaPlayer2/Track/Current")),
        ))),
    ]


OWNER = ":1.42"
ALIAS = "org.mpris.MediaPlayer2.IrisNext"
ROOT = "/org/a11y/atspi/accessible/root"
WINDOW = "/org/a11y/atspi/accessible/0/0"
PEER = "/org/a11y/atspi/accessible/1/0"
CLOCK = "/org/a11y/atspi/accessible/0/9"
TIMELINE = ((OWNER, CLOCK), (OWNER, ROOT), (OWNER, WINDOW), 0, 0,
            ("org.a11y.atspi.Value",), "播放进度", 51, "", (0, 0))


def frame(path, active=False):
    return ((OWNER, path), (OWNER, ROOT), (OWNER, ROOT), 0, 0,
            ("org.a11y.atspi.Accessible",), "Iris", 23, "", (2 if active else 0, 0))


class Evidence(unittest.TestCase):
    def test_playback_status_requires_the_actual_capabilities_and_fixed_metadata(self):
        self.assertEqual(run.status(properties()), "Playing")
        self.assertEqual(run.status(properties("Paused")), "Paused")
        expected = properties()
        encoded = expected[-1][1][1]
        for bad in [
            expected[1:], expected + [expected[-1]], properties("Loading"),
            expected + [("Position", (b"x", 23))],
            [*expected[:3], ("CanSeek", (b"b", True)), *expected[4:]],
            [*expected[:-1], ("Metadata", (b"a{sv}", encoded + (("xesam:url", (b"s", "secret")),)))],
            [*expected[:-1], ("Metadata", (b"a{sv}", (encoded[0], encoded[0])))],
            [*expected[:-1], ("Metadata", (b"a{sv}", (("xesam:title", (b"s", "secret")), encoded[1])))],
            [*expected[:-1], ("Metadata", (b"a{sv}", (encoded[0], ("mpris:trackid", (b"s", encoded[1][1][1])))))],
        ]:
            with self.assertRaises(RuntimeError) as error:
                run.status(bad)
            self.assertNotIn("secret", str(error.exception))

    def test_transition_must_finish_before_a_new_action(self):
        transitional = properties()
        transitional[1:3] = [("CanPlay", (b"b", False)), ("CanPause", (b"b", False))]
        self.assertIsNone(run.status(transitional))

    def test_owner_must_be_the_players_unique_name_on_the_same_bus(self):
        bus = Mock()
        bus.call.side_effect = [":1.11", 741]
        self.assertEqual(run.endpoint(bus, 741), ":1.11")
        self.assertEqual([c.args[3] for c in bus.call.call_args_list], ["GetNameOwner", "GetConnectionUnixProcessID"])
        self.assertIn(ALIAS, bus.call.call_args_list[0].args[-1])
        for owner, pid in [(":1.11", 999), (ALIAS, 741), (":1.2' ,", 741)]:
            bus.call.side_effect = [owner, pid]
            with self.assertRaises(RuntimeError):
                run.endpoint(bus, 741)
        bus.call.side_effect = run.BusError("org.freedesktop.DBus.Error.NameHasNoOwner")
        self.assertIsNone(run.endpoint(bus, 741))
        bus.call.side_effect = run.BusError("org.freedesktop.DBus.Error.NoReply")
        with self.assertRaises(run.BusError):
            run.endpoint(bus, 741)

    def test_stale_method_targets_retired_unique_name_once(self):
        for reply in ["ServiceUnknown", "NameHasNoOwner", "UnknownObject", "NoReply", "AccessDenied", None]:
            bus = Mock()
            if reply:
                bus.call.side_effect = run.BusError("org.freedesktop.DBus.Error." + reply)
            if reply in ("ServiceUnknown", "NameHasNoOwner"):
                run.reject_stale(bus, ":1.11")
            else:
                with self.assertRaises(RuntimeError):
                    run.reject_stale(bus, ":1.11")
            bus.call.assert_called_once_with(":1.11", "/org/mpris/MediaPlayer2",
                                             "org.mpris.MediaPlayer2.Player", "Pause", "")

    def test_alias_release_alone_does_not_prove_retirement(self):
        bus = Mock()
        for connected in (True, False):
            bus.call.return_value = connected
            self.assertEqual(run.gone(bus, ":1.11"), not connected)
            self.assertEqual(bus.call.call_args.args[3:], ("NameHasOwner", "b", "(':1.11',)"))

    def test_real_clock_must_freeze_then_advance_without_a_seek(self):
        self.assertTrue(run.progress(1.2, 1., 1., "Paused"))
        self.assertTrue(run.progress(1.2, 1., 2., "Playing"))
        self.assertFalse(run.progress(.1, 1., 1., "Paused"))
        self.assertFalse(run.progress(1.2, 1., 1., "Playing"))
        for value in [-.1, 0.2, 19., math.nan, math.inf, 50.]:
            with self.assertRaises(RuntimeError):
                run.progress(1.2, 1., value, "Playing")
        with self.assertRaises(RuntimeError):
            run.progress(.4, 1., 1.5, "Paused")

    def test_second_window_must_be_distinct_and_own_keyboard_focus(self):
        self.assertEqual(run.windows([frame(WINDOW), TIMELINE, frame(PEER, True)], OWNER, WINDOW, CLOCK),
                         {WINDOW: False, PEER: True})
        foreign = list(frame(PEER))
        foreign[0] = (":1.99", PEER)
        for rows in [
            [frame(PEER), TIMELINE], [frame(WINDOW), frame(WINDOW), TIMELINE], [frame(WINDOW), foreign, TIMELINE],
            [frame(WINDOW), frame(PEER), frame(PEER + "9"), TIMELINE],
            [frame(WINDOW), frame(PEER)], [frame(WINDOW), frame(PEER), TIMELINE, TIMELINE],
        ]:
            with self.assertRaises(RuntimeError):
                run.windows(rows, OWNER, WINDOW, CLOCK)

    def trial(self):
        ui, bus = Mock(), Mock()
        ui.window, ui.owner = WINDOW, OWNER
        ui.player.pid = ui.pid.return_value = 741
        ui.player.poll.return_value = None
        ui.bus.call.return_value = [frame(WINDOW, True), TIMELINE]
        ui.property.return_value = "暂停"
        bus.properties.return_value = properties()
        bus.call.side_effect = lambda *args: {
            "GetNameOwner": ":1.11", "GetConnectionUnixProcessID": 741,
            "Pause": (), "PlayPause": (),
        }[args[3]]
        trial = run.Trial(ui, bus, "linux-x11")
        trial.owner = ":1.11"
        trial.button = Mock()
        trial.clock = Mock(path=CLOCK)
        return trial

    def test_focus_shift_does_not_change_the_eligible_window_or_bus_identity(self):
        trial = self.trial()
        trial.peer = PEER
        for frames in ([frame(WINDOW, True), frame(PEER)], [frame(WINDOW), frame(PEER)],
                       [frame(WINDOW, True), frame(PEER, True)], [frame(WINDOW, True)]):
            trial.ui.bus.call.return_value = [*frames, TIMELINE]
            with self.assertRaises(RuntimeError):
                trial.command("PlayPause", "Playing", "Paused")
        trial.ui.bus.call.return_value = [frame(WINDOW), frame(PEER, True), TIMELINE]
        self.assertTrue(trial.ready("Playing"))
        trial.ui.pid.return_value = 742
        with self.assertRaises(RuntimeError):
            trial.command("PlayPause", "Playing", "Paused")
        trial.ui.pid.return_value = 741
        trial.owner = ":1.19"
        with self.assertRaises(RuntimeError):
            trial.command("PlayPause", "Playing", "Paused")
        self.assertNotIn("PlayPause", [c.args[3] for c in trial.bus.call.call_args_list])

    def test_ack_and_mpris_status_alone_cannot_prove_native_pause(self):
        trial = self.trial()
        trial.bus.properties.side_effect = [properties(), properties("Paused")]

        def once(step, observe):
            if not observe():
                raise RuntimeError("unconfirmed " + step)

        trial.ui.wait.side_effect = once
        with self.assertRaisesRegex(RuntimeError, "unconfirmed Paused"):
            trial.command("Pause", "Playing", "Paused")
        sent = [c.args for c in trial.bus.call.call_args_list if c.args[3] == "Pause"]
        self.assertEqual(sent, [(":1.11", "/org/mpris/MediaPlayer2", "org.mpris.MediaPlayer2.Player", "Pause", "")])
        trial.ui.property.assert_called_with(trial.button, "Accessible", "Name")

    def test_restricted_mode_must_have_local_playback_and_no_bus_owner(self):
        trial = self.trial()
        trial.owner = None
        with self.assertRaises(RuntimeError):
            trial.ready("Playing")
        trial.bus.call.side_effect = run.BusError("org.freedesktop.DBus.Error.NameHasNoOwner")
        self.assertTrue(trial.ready("Playing"))
        trial.ui.property.return_value = "播放"
        self.assertFalse(trial.ready("Playing"))
        self.assertTrue(trial.ready("Paused"))
        trial.bus.properties.assert_not_called()

    def test_shutdown_cannot_succeed_while_the_alias_or_unique_owner_survives(self):
        for alias, unique in ((True, False), (False, True), (False, False)):
            trial = self.trial()
            trial.bus.call.side_effect = [":1.11", 741, alias, unique,
                                          run.BusError("org.freedesktop.DBus.Error.ServiceUnknown")]
            if alias or unique:
                with self.assertRaisesRegex(RuntimeError, "survived shutdown"):
                    trial.shutdown()
            else:
                trial.shutdown()
                self.assertEqual(trial.bus.call.call_args.args[0], ":1.11")
            trial.ui.shutdown.assert_called_once()

    def test_withdrawal_while_alive_requires_both_names_and_actual_end(self):
        for current, alias, unique in [(48.5, False, False), (50., True, False), (50., False, True),
                                       (50., False, False)]:
            trial = self.trial()
            trial.ui.property.return_value = current
            trial.bus.call.side_effect = [":1.11", 741, alias, unique]

            def observe_once(step, check):
                if not check():
                    raise RuntimeError("unconfirmed " + step)

            trial.ui.wait.side_effect = observe_once
            if current != 50. or alias or unique:
                with self.assertRaises(RuntimeError):
                    trial.finish_queue()
                trial.ui.guard.assert_not_called()
            else:
                trial.finish_queue()
                trial.ui.guard.assert_called_once()
            trial.ui.set_value.assert_called_once_with(trial.clock, 48.5)
            trial.ui.shutdown.assert_not_called()

    def test_non_linux_and_missing_tools_never_touch_the_users_session(self):
        for host in ["darwin", "linux"]:
            with (
                patch.object(run.sys, "platform", host),
                patch.object(run.shutil, "which", return_value=None),
                patch.object(run, "desktop") as desktop,
                self.assertRaises(RuntimeError),
            ):
                run.run(Path("iris"), "linux-wayland")
            desktop.assert_not_called()

    def test_clips_use_opposite_first_frames_with_time_for_real_readback(self):
        with tempfile.TemporaryDirectory() as folder:
            first, second = run.clips(Path(folder))
            header, data = first.read_bytes().split(b"\n", 1)
            self.assertIn(b" F2:1 ", header)
            self.assertEqual(len(data), 100 * (96 * 64 * 3 // 2 + 6))
            half = len(data) // 2
            self.assertNotEqual(data[:half], data[half:])
            self.assertEqual(second.read_bytes(), header + b"\n" + data[half:] + data[:half])


if __name__ == "__main__":
    unittest.main()
