"""Offline safety and failure cases for the memory-only Windows exercise."""
import json
from pathlib import Path
import re
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch

if __package__:
    from . import probe_diagnostics_uia as probe
else:
    import probe_diagnostics_uia as probe


STAGES = ("exercise", "peer", "off")


def transcript(stage, pid=42):
    return [f"{pid} {row}" for row in probe.expected(stage)]


class Observations(unittest.TestCase):
    def test_wrong_owner_missing_duplicate_or_misordered_observation_is_not_evidence(self):
        for stage in STAGES:
            rows = transcript(stage)
            probe.validate(42, stage, "\n".join(rows))
            for index in range(len(rows)):
                with self.assertRaises(RuntimeError):
                    probe.validate(42, stage, "\n".join(rows[:index] + rows[index + 1:]))
            for changed in (rows + rows[-1:], transcript(stage, 41), rows[::-1]):
                with self.assertRaises(RuntimeError):
                    probe.validate(42, stage, "\n".join(changed))
        with self.assertRaises(RuntimeError):
            probe.validate(42, "exercise", "\n".join(transcript("off")))

    def test_observations_follow_real_action_order_and_independent_revocation(self):
        source = probe.MATRIX.partition(".Split(' ')")[0]
        actions = "".join(re.findall("'([a-z ]+)'", source)).split()
        actions += re.findall("Step-Diagnostics '([a-z]+)'", probe.MATRIX)
        expected = [row for row in probe.expected("exercise") if row.startswith("rehearsal ")]
        enabled, pending, received = set(), set(), set()

        def mask(entries):
            return "".join("1" if channel in entries else "0" for channel in ("usage", "errors"))

        covered = set()
        for action, row in zip(actions, expected, strict=True):
            self.assertEqual(row, f"rehearsal {mask(enabled)} {mask(pending)}{mask(received)}")
            received.clear()
            if action in ("usage", "errors"):
                enabled ^= {action}
                pending.discard(action)
            elif action == "sample":
                self.assertFalse(pending)
                covered.add(mask(enabled))
                pending = enabled.copy()
            elif action == "deliver":
                self.assertTrue(pending)
                received, pending = pending, set()
            else:
                self.assertIn(action, ("back", "close"))
                self.assertEqual(mask(pending), "11")
                enabled.clear()
                pending.clear()
        self.assertEqual(covered, {"00", "01", "10", "11"})
        for original, changed in (
            ("rehearsal 11 0100", "rehearsal 11 1100"),  # replayed usage after opt-in
            ("rehearsal 11 1000", "rehearsal 11 0000"),  # cleared unrelated usage
            ("rehearsal 11 0011", "rehearsal 11 1100"),  # unconsumed delivery
            ("rehearsal 00 0000", "rehearsal 01 0000"),
        ):
            output = "\n".join(transcript("exercise"))
            self.assertIn(original, output)
            with self.assertRaises(RuntimeError):
                probe.validate(42, "exercise", output.replace(original, changed, 1))

    def test_only_closed_synthetic_fields_are_compared_in_the_child(self):
        packets = probe.packets()
        usage = json.loads(packets["IRIS_UIA_USAGE"])
        self.assertEqual(usage, json.loads(packets["IRIS_UIA_SORTED"]))
        self.assertEqual(set(usage), {"version", "platform", "counts"})
        self.assertEqual(usage["platform"], "windows")
        self.assertEqual(usage["counts"], dict(open=1, seek=1, play_pause=1, switch_audio=1, under_1s=2,
                                               at_least_3s=2, **{"1s_to_3s": 2}))
        errors = json.loads(packets["IRIS_UIA_ERRORS"])
        self.assertEqual(set(errors), {"errors"})
        self.assertEqual(len(errors["errors"]), 7)
        for entry in errors["errors"]:
            self.assertEqual(set(entry), {"category", "code", "count"})
            self.assertEqual(entry["count"], 2 if entry["code"] == "surface" else 1)
        for name, value in packets.items():
            self.assertLessEqual(len(value.encode()), 1024)
            self.assertIn(".Equals($prefix + $env:" + name + ")", probe.EXERCISE)
        self.assertNotRegex(probe.EXERCISE, r"WriteLine.*(?:Value|line|prefix|env:)")

    def test_actions_are_bound_to_the_owned_window_and_visible_enabled_controls(self):
        for stage in STAGES:
            code = probe.helper(stage)
            self.assertLess(len(subprocess.list2cmdline([code]).encode("utf-16-le")) // 2, 32000)
            self.assertIn("Assert-IrisOwner", code)
            self.assertIn("Active($handle, $player.Id)", code)
            self.assertNotRegex(code, r"(?i)SendKeys|Clipboard|WebRequest|Start-Process|SetForegroundWindow")
            actions = set(re.findall(r"Invoke-Feedback '([^']+)'", code))
            self.assertEqual(actions, {"open-palette", "palette-guide", "palette-feedback",
                                       "feedback-errors", "feedback-privacy"})
            if stage == "off":
                self.assertIn("disabled=True toggle=Off", code)
                self.assertNotIn(".Toggle()", code)
            else:
                for part in ("$pattern.Toggle()", "$node.Current.IsEnabled", "Get-IrisTab 'feedback-usage'",
                             "Get-IrisTab 'feedback-automatic-errors'", "Get-IrisTab \"feedback-$next\"",
                             "Assert-IrisOwner $button", "Assert-IrisOwner $node", "本机模拟接收方",
                             "if ($next -ceq 'sample' -and $states -ceq '11') { Send-IrisKey 13 }"):
                    self.assertIn(part, code)
        peer = probe.helper("peer")
        for part in ("palette-toggle_privacy_mode", "OwnedTransition($player.Id)", "$next -ne $firstHandle",
                     "$privateMode = $true", "private content exposed", "private consent exposed", "$peer.Close()"):
            self.assertIn(part, peer)
        self.assertNotIn("Step-Diagnostics", peer.partition("$privateMode = $true")[2])
        exercise = probe.helper("exercise")
        self.assertIn("(Find-IrisNode 'feedback-deliver' $page).GetCurrentPattern($invoke)", exercise)
        self.assertIn("(Find-IrisNode 'feedback-usage' $page).GetCurrentPattern($toggle)", exercise)
        self.assertIn("Test-IrisRetired 'toggle' { $oldToggle.Toggle() }", exercise)
        self.assertIn("Test-IrisRetired 'delivery' { $oldDelivery.Invoke() }", exercise)
        for stage in ("ordinary", "import", "", "private"):
            with self.assertRaises(RuntimeError):
                probe.helper(stage)
        with patch.object(probe.feedback, "helper", return_value="unrecognized"):
            with self.assertRaises(RuntimeError):
                probe.helper("exercise")


class Session(unittest.TestCase):
    def exercise(self, fault=None):
        self.players = []
        self.events = []
        binary = Path(__file__).resolve()

        def inspect(path, root, env, fixture, action):
            self.root = root
            self.fixture = fixture
            self.assertEqual((path, action), (binary, "init"))
            self.assertEqual(fixture.parent, root)
            self.assertRegex(fixture.name, "^iris-next-restart-[a-f0-9]{32}$")
            self.assertNotIn("IRIS_DEV_DIAGNOSTICS", env)
            (fixture / "iris-next").mkdir(parents=True)
            return {"library": int(fault == "dirty"), "progress": 0}

        def launch(command, *, cwd, env, **streams):
            stage = STAGES[len(self.players)]
            self.assertEqual(cwd, self.root)
            self.assertEqual(command, [binary, "--dev-profile", self.fixture, self.root / "media/clip.y4m"])
            self.assertTrue(command[-1].is_file())
            self.assertEqual(env.get("IRIS_DEV_DIAGNOSTICS"), None if stage == "off" else "memory")
            self.assertNotIn("IRIS_UIA_PID", env)
            for key in ("HOME", "USERPROFILE", "TEMP", "APPDATA"):
                self.assertEqual(env[key], str(cwd))
            self.assertEqual(set(streams.values()), {subprocess.DEVNULL})
            player = MagicMock(pid=90 + len(self.players))
            code = {"exit": 1, "crash": 0xC0000005}.get(fault, 0) if stage == "peer" else 0
            player.wait.return_value = code
            player.poll.return_value = None if fault == "timeout" else code
            self.players.append(player)
            return player

        def command(args, cwd, env, timeout):
            stage = STAGES[len(self.events)]
            self.events.append(stage)
            self.assertEqual(cwd, self.root)
            self.assertEqual(args[-1], probe.helper(stage))
            self.assertEqual(env["IRIS_UIA_PID"], str(self.players[-1].pid))
            self.assertNotIn("IRIS_DEV_DIAGNOSTICS", env)
            if fault == "timeout":
                raise subprocess.TimeoutExpired("sensitive-sample", timeout)
            if fault == "draft":
                (self.fixture / "iris-next/feedback-draft.json").write_text("sensitive-sample")
            if fault == "leak" or (fault == "crash" and stage == "peer"):
                (cwd / "iris-next-dev-leak").mkdir()
            if fault in ("peer", "crash") and stage == "peer":
                return "sensitive-sample"
            return "\n".join(transcript(stage, self.players[-1].pid))

        env = {"SYSTEMROOT": str(binary.parent), "IRIS_DEV_DIAGNOSTICS": "memory", "IRIS_UIA_PID": "1"}
        with patch.dict(probe.os.environ, env), patch.object(probe.sys, "platform", "win32"), \
             patch.object(probe.profile, "_inspect", side_effect=inspect), \
             patch.object(probe.profile, "_command", side_effect=command), \
             patch.object(subprocess, "Popen", side_effect=launch), patch("builtins.print"):
            probe.run(binary)
        self.assertFalse(self.root.exists())

    def test_opt_in_only_in_selected_owned_children_and_clean_teardown(self):
        self.exercise()
        self.assertEqual(self.events, list(STAGES))
        for player in self.players:
            player.kill.assert_not_called()
            player.wait.assert_called_once_with(timeout=3)

    def test_errors_stop_before_another_action_and_do_not_print_contents(self):
        for fault, count in (("dirty", 0), ("timeout", 1), ("draft", 1), ("leak", 1), ("peer", 2)):
            with self.subTest(fault=fault), self.assertRaises(RuntimeError) as error:
                self.exercise(fault)
            self.assertNotIn("sensitive-sample", str(error.exception))
            self.assertFalse(self.root.exists())
            self.assertEqual(len(self.players), count)
            if fault == "timeout":
                self.players[-1].kill.assert_called_once_with()
                self.players[-1].wait.assert_called_once_with(timeout=5)

    def test_nonzero_peer_exit_reports_only_status_and_stops_before_off(self):
        for fault, flags in (
            ("exit", "exit=0x00000001 observations_match=True temporary_profile_left=False"),
            ("crash", "exit=0xC0000005 observations_match=False temporary_profile_left=True"),
        ):
            with self.subTest(fault=fault):
                with self.assertRaises(RuntimeError) as error:
                    self.exercise(fault)
                expected = f"peer diagnostics UIA failed (Iris did not close normally {flags})"
                self.assertEqual(str(error.exception), expected)
                self.assertEqual(self.events, ["exercise", "peer"])
                self.players[-1].wait.assert_called_once_with(timeout=3)
                self.players[-1].kill.assert_not_called()
                self.assertFalse(self.root.exists())

    def test_non_windows_fails_before_inspecting_any_profile(self):
        with patch.object(probe.sys, "platform", "darwin"), patch.object(tempfile, "TemporaryDirectory") as temp:
            with self.assertRaisesRegex(RuntimeError, "Windows"):
                probe.run(Path("unused"))
            temp.assert_not_called()


if __name__ == "__main__":
    unittest.main()
