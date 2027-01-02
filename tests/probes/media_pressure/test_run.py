"""Counterexamples only. No application, OS scheduling, PowerShell or desktop."""

import contextlib
import io
import json
from pathlib import Path
import struct
import tempfile
import unittest
import unittest.mock
import zlib

import linux
import run


def trace(number=1, base=5):
    # Independent expected UIA quarter stops. Two complete zoom cycles.
    scales = ([100] + [119, 141, 168, 200, 168, 141, 119, 100] * 2 if number else []) + [0, 0]
    peer = 205 if number else 0
    rows = []
    for i, scale in enumerate(scales):
        ms = 120 + i * 200 + (1400 if i == len(scales) - 1 else 0)
        color = {0: "BRB" if i == len(scales) - 1 else "-",
                 100: "RGB"[number - 1], 200: "GBR"[number - 1]}.get(scale, "-")
        rows.append(f"17 101 {peer} {number} {i} {ms} {base + ms / 1000:.3f}/90.000 "
                    f"{scale} {color} {20 if scale else 0} 31 {300 + i} 70000000 81000000")
    return "\n".join(rows)


def change(rows, index, field, value):
    lines = rows.splitlines()
    parts = lines[index].split()
    parts[field] = str(value)
    lines[index] = " ".join(parts)
    return "\n".join(lines)


def long_trace(number, base=5):
    # Keep old quarter-stop expectations, then add two independent idle
    # intervals. Reusing pictures must not reset the round identifier.
    lines = trace((number - 1) % 3 + 1 if number else 0, base).splitlines()
    rows = []
    for line in lines:
        fields = line.replace("/90.000", "/180.000").split()
        fields[3] = str(number)
        rows.append(" ".join(fields))
    for offset in (1, 2):
        fields = rows[-1].split()
        fields[4] = str(int(fields[4]) + 1)
        fields[5] = str(int(fields[5]) + 1600)
        fields[6] = f"{base + int(fields[5]) / 1000:.3f}/180.000"
        fields[8] = "RB" if offset == 1 else "BR"
        fields[-1] = str(81000000 - offset * 50000)
        rows.append(" ".join(fields))
    return "\n".join(rows)


class PressureTests(unittest.TestCase):
    def check(self, rows, number=1):
        return run.validate(17, 101, number, 4.2, rows)

    def test_observations_include_peak_zoom_and_two_distinct_recoveries(self):
        for number in range(4):
            result = self.check(trace(number), number)
            self.assertEqual(result["recovery_colors"], "BRB")
            self.assertEqual(result["idle"]["handles"], 318 if number else 301)
            if number:
                self.assertEqual(result["observed_peak"]["handles"], 316)
                self.assertEqual(len(result["zoom_ack_ms"]), 16)
                self.assertEqual(result["zoom_colors"], ("RGRGR", "GBGBG", "BRBRB")[number - 1])

    def test_bounded_long_trial_keeps_first_idle_and_both_later_samples(self):
        for count in (6, 7, 8):
            for number in range(count + 1):
                report = run.validate(17, 101, number, 4, long_trace(number), count)
                self.assertEqual(report["idle"]["private_bytes"], 81000000)
                self.assertEqual([r["elapsed_ms"] for r in report["idle_samples"]], [1600, 3200, 4800])
                self.assertEqual([r["private_bytes"] for r in report["idle_samples"]],
                                 [81000000, 80950000, 80900000])
                if number:
                    self.assertEqual(report["zoom_colors"], ("RGRGR", "GBGBG", "BRBRB")[(number - 1) % 3])
        for invalid in (0, 1, 4, 5, 9, 30):
            with self.assertRaises(RuntimeError):
                run.validate(17, 101, 1, 4, long_trace(1), invalid)

    def test_late_sample_cannot_hide_stall_wrong_source_or_picture(self):
        rows = long_trace(8)
        for bad in ("\n".join(rows.splitlines()[:-1]), change(rows, -1, 8, "R"),
                    change(rows, -2, 6, "10.120/180.000"), change(rows, -1, 6, "13.320/90.000"),
                    change(rows, -1, 5, "8319"), change(rows, 4, 8, "G"), change(rows, 18, 3, 5)):
            with self.assertRaises(RuntimeError):
                run.validate(17, 101, 8, 4, bad, 8)

    def test_failure_identifies_recovery_interval_and_preserves_original_samples(self):
        rows = long_trace(2)
        for i, field, value, reason in (
            (-2, 8, "R", "r2-recover-i2 color-transition elapsed_ms=1600 clock_delta_ms=1600"),
            (-1, 6, "11.720/180.000", "r2-recover-i3 clock elapsed_ms=1600 clock_delta_ms=0"),
            (-1, 5, "8319", "r2-recover-i3 interval elapsed_ms=1599 clock_delta_ms=1600"),
            (-1, 6, "11.000/180.000", "r2-recover-i3 invalid clock"),
        ):
            with self.subTest(reason=reason), self.assertRaisesRegex(RuntimeError, reason):
                run.validate(17, 101, 2, 4, change(rows, i, field, value), 8)
        with self.assertRaisesRegex(RuntimeError, "r0-base-i1 color-transition"):
            run.validate(17, 101, 0, 4, change(trace(0), -1, 8, "B"))

    def test_invalid_pixel_fails_at_first_occurrence_with_redacted_timing(self):
        ps = run.helper()
        start = ps.index("if ($point -cnotin 'R','B')")
        failure = ps[start:ps.index("throw 'invalid video color'", start)]
        self.assertNotRegex(failure, r"Read-Point|PictureColor|Wait-Iris|Sleep|SetFocus|continue|break")
        self.assertIn("::Active($live, $player.Id)", failure)
        self.assertIn("Read-Playback", failure)
        self.assertIn("$script:windowClock", failure)
        self.assertIn("$sourcePhase + '-i' + $pass", ps)
        self.assertIn("Start-Sleep -Milliseconds 80", ps)
        self.assertIn("while ($idle.ElapsedMilliseconds -lt 1600)", ps)
        self.assertIn("-g' + $gap", failure)
        self.assertIn("-t' + $tick", failure)
        for detail in ("r2-recover-i1-s0-green-t2-gna-v31200-31200-failed",
                       "r2-recover-i3-s19-other-t1599-g85-v121200-122700-failed",
                       "r0-base-i1-s8-other-t770-g82-v2700-na-failed"):
            message = f"UIA {detail} line 392 RuntimeException"
            rejected = unittest.mock.Mock(returncode=1, stderr=message)
            with unittest.mock.patch.object(run.profile.subprocess, "run", return_value=rejected), \
                    unittest.mock.patch.object(run.profile.subprocess, "CREATE_NO_WINDOW", 0, create=True), \
                    self.assertRaisesRegex(RuntimeError, "^" + message + "$"):
                run.profile._command([], Path("."), {}, 30)

    def test_transition_colors_are_only_diagnostics_after_the_original_guard(self):
        helper = run.helper()
        self.assertEqual(helper.count("value = GetPixel("), 1)
        self.assertIn(run.animation.PIXEL.partition('    return "?";')[0], helper)
        self.assertIn('return "?";', helper)
        for code in ("black", "dark", "mix", "gray", "other"):
            self.assertIn('"' + code + '"', helper)
        self.assertIn("[IrisForward.Frame]::Unknown", helper)
        # 90.9 s (frame 909) and 91.0 s (910) straddle a plate change,
        # not a source crossfade.
        with tempfile.TemporaryDirectory() as folder:
            clip, _ = run.make_inputs(Path(folder), 8)
            with clip.open("rb") as stream:
                start = len(stream.readline())
                for index, color in ((909, (81, 90, 240)), (910, (41, 240, 110))):
                    stream.seek(start + index * 9222)
                    self.assertEqual(stream.read(9222), b"FRAME\n" + bytes([color[0]]) * 6144
                                     + bytes([color[1]]) * 1536 + bytes([color[2]]) * 1536)

    def test_invalid_point_has_bounded_contrast_only_after_irrevocable_failure(self):
        ps = run.helper()
        self.assertEqual(ps.count("::FailurePoints("), 1)
        fault = ps.index("if ($point -cnotin 'R','B')")
        diagnostic = ps.index("::FailurePoints(")
        self.assertLess(fault, diagnostic)
        self.assertLess(diagnostic, ps.index("throw 'invalid video color'", fault))
        self.assertIn("[IrisForward.Frame]::Gone($peer)", ps[fault:diagnostic])
        self.assertIn("Read-Playback", ps[fault:diagnostic])
        code = ps[ps.index("public static string FailurePoints("):ps.index("\n'@", ps.index("public static string FailurePoints("))]
        for guard in ("Ready(hwnd, pid)", "Active(hwnd, pid)", "process.HasExited",
                      "GetWindowRect", "GetClientRect", "PictureColor(hwnd, pid,", "250"):
            self.assertIn(guard, code)
        self.assertNotRegex(code, r"GetPixel|GetDC|SetForegroundWindow|Sleep|PostMessage|GetDesktopWindow")
        self.assertEqual(ps.count("value = GetPixel("), 1)
        self.assertEqual(ps.count("Start-Sleep -Milliseconds 80"), 1)

    def test_supplementary_points_never_replace_failed_center_or_leak_unchecked_rows(self):
        player = unittest.mock.Mock(pid=17)
        player.poll.return_value = None
        trial = run.Trial(Path("iris.exe"), Path("."), {"SYSTEMROOT": "windows"})
        base = "\n".join(long_trace(8, 86.68).splitlines()[:18]) + "\n"
        message = "UIA r8-recover-i1-s0-mix-t17-gna-v90200-90300-failed line 398 RuntimeException"
        stamp = "contrast 17 101 8 1 0 B "

        def replay(line):
            trial.history = {}
            failure = run.PressureFailed(message, base + line + "\n")
            with unittest.mock.patch.object(run, "pressure_command", side_effect=failure), \
                    self.assertRaisesRegex(RuntimeError, "^" + message + "$"):
                trial.pressure(player, 101, 8, 86, 8)
            partial = trial.history["partial_round"]
            self.assertEqual(len(partial["samples"]), 18)
            self.assertNotIn("private-token", json.dumps(partial))
            return partial.get("failure_points")

        for colors in (("rg", "mix", "rg"), ("mix", "mix", "mix"), ("r", "r", "r")):
            probe = replay(stamp + f"{colors[0]} 27 {colors[1]} 45 {colors[2]} 63")
            self.assertEqual(probe["ready"], "B")
            self.assertEqual(probe["failed"], "mix")
            self.assertEqual([probe[key]["class"] for key in ("left", "below", "right")], list(colors))
            self.assertEqual(probe["right"]["elapsed_ms"], 63)
        self.assertEqual(replay(stamp + "blocked")["status"], "blocked")
        valid = stamp + "rg 27 mix 45 rg 63"
        for line in (valid.replace("17 ", "18 "), valid.replace("101 ", "109 "),
                     valid.replace("8 1 0", "8 1 1"), valid.replace("8 1 0", "7 1 0"),
                     valid.replace(" B ", " X "), valid.replace("27", "81"),
                     valid.replace("63", "270"), valid.replace("mix", "private-token"),
                     valid + "\n" + valid, ""):
            self.assertIsNone(replay(line))

    def test_nonzero_exit_keeps_valid_prefix_without_disclosing_raw_streams(self):
        problem = "UIA r8-recover-i1-s0-black-t18-gna-v90900-91000-failed line 391 RuntimeException"
        for diagnostic in (problem, "private message"):
            player = unittest.mock.Mock(pid=17)
            player.poll.return_value = None
            trial = run.Trial(Path("iris.exe"), Path("."), {"SYSTEMROOT": "windows"})
            trial.history = {}
            rows = long_trace(8, base=87).splitlines()[:18]
            result = unittest.mock.Mock(returncode=1, stderr=diagnostic,
                                        stdout="\n".join(rows + ["foreign-private"]))
            with unittest.mock.patch.object(run.subprocess, "run", return_value=result), \
                    unittest.mock.patch.object(run.subprocess, "CREATE_NO_WINDOW", 0, create=True), \
                    self.assertRaises(RuntimeError) as error:
                trial.pressure(player, 101, 8, 86, 8)
            samples = trial.history["partial_round"]["samples"]
            self.assertEqual(len(samples), 18)
            self.assertEqual(samples[-1]["step"], 17)
            self.assertNotIn("private message", str(error.exception))
            self.assertNotIn("foreign-private", json.dumps(trial.history))
            if diagnostic == problem:
                self.assertEqual(str(error.exception), problem)

    def test_complete_rows_cannot_override_helper_failure_and_truncated_line_is_discarded(self):
        trial = run.Trial(Path("iris.exe"), Path("."), {"SYSTEMROOT": "windows"})
        player = unittest.mock.Mock(pid=17)
        player.poll.return_value = None
        for end, expected in (("\n", 21), ("", 20)):
            trial.history = {}
            raw = long_trace(8) + end
            with unittest.mock.patch.object(run, "pressure_command",
                                           side_effect=run.PressureFailed("failed", raw)), \
                    self.assertRaisesRegex(RuntimeError, "failed"):
                trial.pressure(player, 101, 8, 4, 8)
            self.assertEqual(len(trial.history["partial_round"]["samples"]), expected)

    def test_long_video_cannot_change_owner_hwnd_or_duration(self):
        trial = run.Trial(Path("ordinary.exe"), Path("."), {})
        player = unittest.mock.Mock(pid=17)
        player.poll.return_value = None
        first = "17 101 normal 0 0 96.100/180.000"
        last = "17 101 normal 1 1600 97.700/180.000"
        trial._uia = unittest.mock.Mock(return_value=first + "\n" + last)
        prior = {180: (101, 96)}
        self.assertEqual(trial.video(player, 180, prior), (101, 97.7))
        for invalid in (last.replace("17 ", "18 "), last.replace("101", "102"), last.replace("180.", "90."),
                        last.replace("97.700", "96.100"), last.replace("normal", "private"), ""):
            trial._uia.return_value = first + "\n" + invalid
            with self.assertRaises(RuntimeError):
                trial.video(player, 180, prior)

    def test_original_clock_alone_omitted_rows_or_reordered_work_fail(self):
        output = trace()
        rows = output.splitlines()
        for bad in ("17 101 normal 0 0 1.000/90.000\n17 101 normal 1 1600 2.600/90.000",
                    "\n".join(rows[:-1]), "\n".join(rows + rows[-1:]),
                    "\n".join(rows[:4] + [rows[6], rows[5], rows[4]] + rows[7:])):
            with self.assertRaises(RuntimeError):
                self.check(bad)

    def test_rejects_wrong_owner_primary_peer_epoch_and_replayed_clock(self):
        for field, value in [(0, 18), (1, 109), (2, 101), (2, 210), (3, 2), (5, 75),
                             (6, "3.000/90.000"), (6, "5.320/50.000"), (6, "nan/90.000")]:
            with self.subTest(field=field), self.assertRaises(RuntimeError):
                self.check(change(trace(), 1, field, value))

    def test_rejects_frozen_playback_under_load_even_if_recovery_moves(self):
        rows = trace()
        for i in range(1, 9):
            rows = change(rows, i, 6, "5.120/90.000")
        with self.assertRaises(RuntimeError):
            self.check(rows)

    def test_stale_pixels_label_only_zoom_bad_resources_or_missing_recovery_fail(self):
        for i, field, value in [(1, 7, 118), (4, 8, "R"), (0, 8, "?"), (8, 8, "G"),
                                (8, 9, 8000), (10, 10, 0), (12, 11, 0), (0, 12, 0), (13, 13, -1),
                                (17, 7, 100), (18, 8, "RR"), (18, 6, "8.520/90.000")]:
            with self.subTest(i=i, field=field), self.assertRaises(RuntimeError):
                self.check(change(trace(), i, field, value))

    def test_helper_uses_owned_foreground_only_and_never_dispatches_global_input(self):
        helper = run.helper()
        for check in ("GetWindowThreadProcessId", "WindowFromPoint", "CheckPoint(", "Get-Frames",
                      "Assert-Owner", "Assert-Photo", "photo-scale", "photo-actual", "photo-image",
                      "Read-Frame $live", "GetForegroundWindow", "WindowPattern", "$player.HandleCount"):
            self.assertIn(check, helper)
        for forbidden in ("SendInput", "SetForegroundWindow", "PostMessage", "SendKeys", "Stop-Process",
                          "GetDesktopWindow", "GetWindowDC", "CopyFromScreen", "MainWindowHandle"):
            self.assertNotIn(forbidden, helper)
        self.assertLess(len(helper.encode("utf-16-le")) // 2 + 512, 32767)

    def test_visible_video_requires_both_flanks_before_sampling(self):
        gate = run.PRESSURE.split("$readyColor = Wait-Iris 'visible-video' {", 1)[1].split(
            "Write-Sample $step 0 '-' 0", 1)[0]
        self.assertEqual(gate.count("Read-Point $live "), 3)
        self.assertEqual(gate.count("return "), 1)
        self.assertIn("if ($observedReady -cin 'R','B') {", gate)
        self.assertIn("$left = Read-Point $live 0.35 0.5 ", gate)
        self.assertIn("$right = Read-Point $live 0.65 0.5 ", gate)
        self.assertIn("if ($left -ceq $observedReady -and $right -ceq $observedReady) {", gate)
        self.assertNotIn("Start-Sleep", gate)
        self.assertIn("return $observedReady", gate)

    def test_hidden_window_must_not_satisfy_release(self):
        helper = run.helper()
        self.assertIn("GetWindowThreadProcessId(hwnd, out owner) == 0", helper)
        self.assertEqual(helper.count("$pattern.Close()"), 1)
        close = helper.index("$pattern.Close()")
        self.assertLess(close, helper.index("[IrisForward.Frame]::Gone($peer)", close))
        self.assertIn("Assert-Photo $image\n        $pattern.Close()", helper)

    def test_foreground_loss_reports_round_and_pixel_call_site_without_retry(self):
        helper = run.helper()
        point = helper[helper.index("function Read-Point("):helper.index("function Read-ZoomColor(")]
        self.assertIn("$script:editPhase = 'r' + $round + '-' + $phase", point)
        self.assertIn("::Ready($frame, $player.Id)", point)
        self.assertLess(point.index("::Active($frame, $player.Id)"), point.index("::PictureColor("))
        self.assertEqual(point.count("::PictureColor("), 1)
        self.assertNotRegex(point, r"SetFocus|Sleep|Wait-Iris|Get-Frames|while|WriteLine")
        self.assertIn("'zoom-' + $step + '-p' + $observed", helper)
        self.assertIn("Read-Point $peer $x $y $phase", helper)
        self.assertIn("Read-Point $live 0.5 0.5 ($videoPhase + '-ready')", helper)
        self.assertIn("Read-Point $live 0.5 0.5 ($videoPhase + '-s' + $index)", helper)
        for phase in ("r0-base-ready", "r3-recover-s19", "r1-zoom-16-p100"):
            for suffix in ("point-entry-inactive", "point-foreground-failed", "point-client-moved-failed"):
                message = f"UIA {phase}-{suffix} line 223 RuntimeException"
                # Exercise the real redacting watchdog used by Vicon.
                failure = unittest.mock.Mock(returncode=1, stderr=message)
                with unittest.mock.patch.object(run.profile.subprocess, "run", return_value=failure), \
                        unittest.mock.patch.object(run.profile.subprocess, "CREATE_NO_WINDOW", 0, create=True), \
                        self.assertRaisesRegex(RuntimeError, "^" + message + "$"):
                    run.profile._command([], Path("."), {}, 30)

    def test_media_clock_and_color_witness_are_independent_of_the_player(self):
        with tempfile.TemporaryDirectory() as tmp:
            video, images = run.make_inputs(Path(tmp))
            with video.open("rb") as stream:
                self.assertIn(b" F10:1 ", stream.readline())
                frames = [stream.read(9222) for _ in range(900)]
                self.assertFalse(stream.read())
            self.assertEqual([frame[6] for frame in frames], ([81] * 10 + [41] * 10) * 45)
            self.assertEqual(len(images), 3)
            colors = (b"\xff\0\0", b"\0\xff\0", b"\0\0\xff")
            for index, path in enumerate(images):
                png = path.read_bytes()
                self.assertEqual(struct.unpack(">II", png[16:24]), (4096, 3072))
                row = zlib.decompressobj().decompress(png[41:], 4096 * 3 + 1)
                self.assertEqual(row[:1], b"\0")
                for dx, wanted in ((96, colors[index]), (48, colors[(index + 1) % 3])):
                    pos = 1 + (2048 + dx) * 3
                    self.assertEqual(row[pos:pos + 3], wanted)

    def test_unavailable_environment_does_not_pass_or_expose_paths(self):
        stderr = io.StringIO()
        with unittest.mock.patch.object(run.sys, "platform", "linux"), contextlib.redirect_stderr(stderr):
            self.assertNotEqual(run.main(["--ordinary-bin", "secret-path/iris.exe"]), 0)
        self.assertNotIn("secret-path", stderr.getvalue())

    def test_ordinary_replay_requires_survivor_profile_release_and_unchanged_inputs(self):
        for count, fault in ((3, None), (8, None), (8, "late"), (3, "release"),
                             (3, "fixture"), (3, "owner")):
            with self.subTest(fault=fault), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp).resolve()
                env = run.forward.restart.environment("windows", root, {"SYSTEMROOT": "windows"})
                trial = run.Trial(root / "ordinary.exe", root, env)
                player = unittest.mock.Mock(pid=17)
                player.poll.return_value = None
                forwarded, seen = [], []

                def command(*args, rejected=False):
                    if rejected:
                        self.assertEqual(args, ("--probe-video",))
                        return b"usage: iris [--check-startup]"
                    self.assertEqual(args[:2], ("--profile-dir", root / "profile"))
                    if args[2] == "--init-profile":
                        profile = args[1] / "iris-next"
                        profile.mkdir()
                        (profile / "profile.id").write_bytes(b"isolated")
                        return b"iris-next: profile initialized\n"
                    if args[2] == "--verify-profile":
                        if fault == "fixture":
                            (root / "media" / "RG.png").write_bytes(b"changed")
                        return b"" if fault == "release" else b"iris-next: profile verified\n"
                    self.assertEqual(args[2], "--")
                    forwarded.append(args[3].name)
                    return b""

                def inspect(argv, cwd, environment, timeout):
                    self.assertEqual((cwd, timeout), (root, 30))
                    self.assertEqual(environment["IRIS_UIA_LIVE"], "101")
                    self.assertEqual(environment["IRIS_UIA_PID"], "17")
                    self.assertEqual(argv[-1], run.helper())
                    index = int(environment["IRIS_UIA_ROUND"])
                    self.assertEqual(int(environment["IRIS_UIA_ROUNDS"]), count)
                    seen.append(index)
                    if count == 8:
                        rows = long_trace(index, 5 + 12 * index)
                        for i in (1, 2, 3):
                            rows = change(rows, -i, 13, 81000000 + index * (2 - i) * 100)
                        if fault == "late" and index == 8:
                            raise run.PressureFailed("synthetic failure", "\n".join(rows.splitlines()[:18]) + "\n")
                        return rows
                    if fault == "owner" and index == 1:
                        player.poll.return_value = 1
                    return trace(index, 5 + 10 * index)

                trial.run = command
                trial.window = unittest.mock.Mock(return_value=contextlib.nullcontext(player))
                trial.observe = unittest.mock.Mock(side_effect=[{90: (101, 4)}, {90: (101, 42)}])
                trial._uia = unittest.mock.Mock(side_effect=[
                    "17 101 normal 0 0 2.400/180.000\n17 101 normal 1 1600 4.000/180.000",
                    "17 101 normal 0 0 110.400/180.000\n17 101 normal 1 1600 112.000/180.000",
                ])
                trial.close = unittest.mock.Mock()
                stats_replies = [
                    "stats 17 101 12 0 0 none 0 0 1 1 0\n",
                    "stats 17 101 940 0 1 none 0 0 1 1 0\n",
                ]
                with unittest.mock.patch.object(run.forward.restart, "check_initialized"), \
                        unittest.mock.patch.object(run, "pressure_command", side_effect=inspect), \
                        unittest.mock.patch.object(run, "stats_command", side_effect=stats_replies):
                    if fault == "late":
                        stdout, stderr = io.StringIO(), io.StringIO()

                        def local_run(binary, count, history, diagnose_transition=False):
                            return trial.exercise(count, history)

                        with unittest.mock.patch.object(run, "run", side_effect=local_run), \
                                contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                            self.assertEqual(run.main(["--ordinary-bin", "iris.exe", "--rounds", "8"]), 1)
                        failure = json.loads(stdout.getvalue())
                        self.assertEqual(failure["status"], "failed")
                        self.assertEqual(failure["schema"], "iris.media-pressure-failure/1")
                        self.assertEqual(failure["completed_rounds"], 7)
                        self.assertEqual(len(failure["rounds"]), 7)
                        self.assertIn("idle_samples", failure["baseline"])
                        self.assertEqual(failure["partial_round"]["number"], 8)
                        self.assertEqual(len(failure["partial_round"]["samples"]), 18)
                        self.assertNotIn("profile_released", failure)
                        self.assertNotIn("final_position_s", failure)
                        trial.close.assert_not_called()
                        continue
                    if fault:
                        with self.assertRaises(RuntimeError):
                            trial.exercise()
                        if fault == "owner":
                            self.assertEqual(seen, [0, 1])
                            trial.close.assert_not_called()
                        continue
                    result = trial.exercise(count)
                    self.assertEqual(result["telemetry"]["baseline"]["dropped_frames"], {"vo": 0, "decoder": 0})
                    self.assertEqual(result["telemetry"]["final"]["dropped_frames"], {"vo": 0, "decoder": 1})
                    self.assertEqual(result["telemetry"]["final"]["textures"], {"total": 1, "stage": 1, "tiles": 0})
                    self.assertEqual(run._unmeasured(result["telemetry"]), ["audio", "scheduler_priority"])
                    if count == 8:
                        self.assertEqual(seen, list(range(9)))
                        self.assertEqual(forwarded, (["RG.png", "GB.png", "BR.png"] * 3)[:8])
                        self.assertEqual(result["final_position_s"], 112)
                        self.assertEqual(result["same_picture_private_delta_bytes"], [
                            dict(round=i, previous_round=i - 3, by_idle_sample=[-300, 0, 300])
                            for i in range(4, 9)
                        ])
                        trial.close.assert_called_once_with(player, {180: (101, 112)}, 180)
                        continue
                    self.assertNotIn("same_picture_private_delta_bytes", result)
                    self.assertNotIn("idle_samples", result["baseline"])
                    self.assertEqual(seen, [0, 1, 2, 3])
                    self.assertEqual(forwarded, ["RG.png", "GB.png", "BR.png"])
                    self.assertEqual(len(result["input_sha256"]), 4)
                    self.assertEqual(result["final_position_s"], 42)
                    self.assertEqual(trial.observe.call_args.args[2], {90: (101, 40.12)})
                    trial.close.assert_called_once_with(player, {90: (101, 42)}, 90)

    def test_attribution_trace_animations_projection_and_rg_gb_classification(self):
        ps = run.helper()
        for token in ("SystemParametersInfoW", "0x1042", "0x0048", "ProjectCenter(",
                      '"rg"', '"gb"', "Write-Trace 'close_start'", "Write-Trace 'close_end'",
                      "Write-Trace 'first_gone'", "Write-Trace 'ready'", "Write-Trace 'step17'",
                      "Write-Trace 'fail'"):
            self.assertIn(token, ps)
        # Verify anim + monotonic trace + projection parse cleanly alongside pressure rows.
        diag_prefix = "\n".join([
            "anim 17 101 1 0",
            "trace 17 101 1 close_start 3400 inner",
            "trace 17 101 1 close_end 3404 -",
            "trace 17 101 1 first_gone 3412 -",
            "trace 17 101 1 ready 3420 rg",
            "trace 17 101 1 ready 3435 B",
            "trace 17 101 1 step17 3450 B",
            "trace 17 101 1 s0-i1 3452 B",
        ])
        diag = {}
        report = run.validate(17, 101, 1, 4.2, diag_prefix + "\n" + trace(1), 3, diagnostics=diag)
        self.assertEqual(diag["windows_animations"],
                         {"client_area_animation": True, "min_animate": False})
        self.assertEqual(report["projected_center"], "inner")
        self.assertEqual([e["event"] for e in report["trace"]],
                         ["close_start", "close_end", "first_gone", "ready", "ready", "step17", "s0-i1"])
        # Non-monotonic trace timestamps or wrong owner must be rejected.
        bad_trace = diag_prefix.replace("3404", "3399") + "\n" + trace(1)
        with self.assertRaises(RuntimeError):
            run.validate(17, 101, 1, 4.2, bad_trace, 3)
        # rg and gb center failures are accepted by failure_points alongside mix.
        base = "\n".join(long_trace(8, 86.68).splitlines()[:18]) + "\n"
        for code in ("rg", "gb", "mix"):
            msg = f"UIA r8-recover-i1-s0-{code}-t17-gna-v90200-90300-failed line 410 RuntimeException"
            raw = ("anim 17 101 1 1\ntrace 17 101 8 close_start 3400 outer\n"
                   + base + "trace 17 101 8 fail 3480 " + code + "\n"
                   + "contrast 17 101 8 1 0 B rg 20 mix 40 gb 60\n")
            samples = []
            try:
                run.validate(17, 101, 8, 86, raw, 8, samples)
            except RuntimeError:
                pass
            fp = run.failure_points(run.PressureFailed(msg, raw), 17, 101, 8, samples)
            self.assertEqual(fp["failed"], code)
            self.assertEqual(fp["status"], "observed")

    def test_stats_and_diagnose_helpers_stay_bounded_and_parse_strictly(self):
        for script in (run.stats_helper(), run.diagnose_helper()):
            self.assertLess(len(script.encode("utf-16-le")) // 2 + 512, 32767)
            for forbidden in ("SendInput", "SetForegroundWindow", "PostMessage", "SendKeys",
                              "Stop-Process", "GetDesktopWindow", "GetWindowDC", "CopyFromScreen",
                              "MainWindowHandle"):
                self.assertNotIn(forbidden, script)
        parsed = run.parse_stats_line(17, 101, "stats 17 101 120 2 1 active 1 3 5 1 4\n")
        self.assertEqual(parsed, {
            "received_frames": 120,
            "dropped_frames": {"vo": 2, "decoder": 1},
            "audio_output": "active",
            "worker_backlog": {"active": 1, "pending": 3},
            "textures": {"total": 5, "stage": 1, "tiles": 4},
        })
        self.assertEqual(run._unmeasured({"final": parsed}), ["scheduler_priority"])
        for bad in (
            "stats 18 101 120 0 0 none 0 0 1 1 0\n",
            "stats 17 101 120 0 0 none 0 0 3 1 1\n",
            "stats 17 101 120 0 0 unknown 0 0 1 1 0\n",
        ):
            with self.assertRaises(RuntimeError):
                run.parse_stats_line(17, 101, bad)
        anim, v_out = run.parse_diagnose_video(
            17, 101,
            "anim 17 101 1 0\ndv 17 101 100 1.980 R\ndv 17 101 125 2.005 mix\ndv 17 101 150 2.030 B\n",
        )
        self.assertEqual(anim, {"client_area_animation": True, "min_animate": False})
        self.assertEqual(v_out["non_rb_count"], 1)
        self.assertEqual(v_out["non_rb_samples"][0]["class"], "mix")
        _, p_out = run.parse_diagnose_photo(
            17, 101, "RG.png",
            "anim 17 101 1 0\ndp_meta 17 101 outer 11.240 200 204 212\n"
            "dp 17 101 215 mix\ndp 17 101 240 B\n",
        )
        self.assertEqual(p_out["photo"], "RG.png")
        self.assertEqual(p_out["projected_center"], "outer")
        self.assertEqual(p_out["non_blue_count"], 1)
        self.assertEqual(p_out["non_blue_samples"][0]["class"], "mix")


class LinuxPressureTests(unittest.TestCase):
    def _complete_inventory(self, session="linux-x11"):
        env = dict(system="linux", architecture="x86_64", session_hint=session,
                   distribution="ubuntu", os_version="24.04", glibc="2.39",
                   mpv_files="found-load-untested")
        env.update({"pkg_config_" + key: "1.2" for key in linux.platform["packages"](session)})
        return linux.platform["record"](session, env, "0" * 40, False, "2026-01-01T00:00:00Z")

    def test_parses_bilingual_media_statistics_and_proc_status(self):
        zh = ("1280 × 720 px\n4.50 秒   1.00×\n窗口接收 45 帧\n每秒接收 10.0 帧\n"
              "丢帧 VO 1 / 解码 0\n音频输出 活跃\n预览队列 活跃 0 / 待处理 2\n"
              "活动纹理 4（画面 1 / 缩略图 3）")
        en = ("1280 × 720 px\n4.50 s   1.00×\nWindow received 45 frames\nReceived 10.0 fps\n"
              "Dropped VO 1 / decoder 0\nAudio output active\nPreview queue active 0 / pending 2\n"
              "Active textures 4 (stage 1 / tiles 3)")
        expected = {
            "received_frames": 45,
            "dropped_frames": {"vo": 1, "decoder": 0},
            "audio_output": "active",
            "worker_backlog": {"active": 0, "pending": 2},
            "textures": {"total": 4, "stage": 1, "tiles": 3},
        }
        self.assertEqual(linux.parse_stats_text(zh), expected)
        self.assertEqual(linux.parse_stats_text(en), expected)
        # IR-151: audio-bearing videos include `· 音画差` / `· A/V` sync suffixes.
        for sample_text, want_audio in (
            (zh.replace("音频输出 活跃", "音频输出 活跃 · 音画差 -18 ms"), "active"),
            (zh.replace("音频输出 活跃", "音频输出 未激活 · 音画差 -"), "inactive"),
            (en.replace("Audio output active", "Audio output active · A/V +12 ms"), "active"),
            (en.replace("Audio output active", "Audio output inactive · A/V -"), "inactive"),
        ):
            with self.subTest(want_audio=want_audio, sample=sample_text):
                parsed = linux.parse_stats_text(sample_text)
                self.assertEqual(parsed["audio_output"], want_audio)
        # Windows STATS_SCRIPT must match the same A/V suffix formats and fail closed when audio line is missing.
        import re as _re
        win_audio_match = _re.search(r"elseif \(\$t -cmatch '([^']+)'\)\s*\{\s*\$raw", run.STATS_SCRIPT)
        self.assertIsNotNone(win_audio_match)
        win_audio_re = _re.compile(win_audio_match.group(1))
        for line in (
            "音频输出 活跃 · 音画差 -18 ms",
            "音频输出 未激活 · 音画差 -",
            "音频输出 无音轨",
            "Audio output active · A/V +12 ms",
            "Audio output inactive · A/V -",
            "Audio output none",
        ):
            self.assertIsNotNone(win_audio_re.fullmatch(line), line)
        self.assertIn("$audio = $null", run.STATS_SCRIPT)
        self.assertIn("$null -eq $audio", run.STATS_SCRIPT)
        with self.assertRaises(linux.InvalidMeasurement):
            linux.parse_stats_text(en.replace("Audio output active\n", ""))
        with self.assertRaises(linux.InvalidMeasurement):
            linux.parse_stats_text(en.replace("Active textures 4", "Active textures 9"))
        proc = linux.parse_proc_status("Name:\tiris\nVmRSS:\t   65536 kB\nThreads:\t12\n", 42)
        self.assertEqual(proc, {"rss_bytes": 65536 * 1024, "threads": 12, "fds": 42})

    def test_verifies_x11_and_wayland_receipts_and_rejects_tampering(self):
        for session in ("linux-x11", "linux-wayland"):
            inv = self._complete_inventory(session)
            tel_base = {
                "received_frames": 20,
                "dropped_frames": {"vo": 0, "decoder": 0},
                "audio_output": "none",
                "worker_backlog": {"active": 0, "pending": 0},
                "textures": {"total": 1, "stage": 1, "tiles": 0},
            }
            tel_final = dict(tel_base, received_frames=65)
            res = {"rss_bytes": 50_000_000, "threads": 10, "fds": 30}
            sample = linux.record(
                inv, "a" * 64, ["1" * 64, "2" * 64, "3" * 64, "4" * 64],
                {"clock_s": 1.5, "telemetry": tel_base, "resources": res},
                [{"round": 1, "seek_ms": 40, "photo_switch_ms": 80, "zoom_ack_ms": 30,
                  "recovery_clock_s": 7.8, "resources": res}],
                tel_final, res, True, created_at="2026-01-01T00:00:01Z",
            )
            self.assertEqual(linux.verify(sample)["session"], session)
            self.assertEqual(sample["unmeasured"], ["scheduler_priority", "audio"])
            tampered = dict(sample, profile_released=False)
            with self.assertRaises(linux.InvalidMeasurement):
                linux.verify(tampered)
            # IR-149: reject zero-frame and non-advancing received_frames receipts.
            for bad_base, bad_final in (
                (dict(tel_base, received_frames=0), dict(tel_base, received_frames=0)),
                (tel_base, dict(tel_base)),
            ):
                with self.assertRaises(linux.InvalidMeasurement):
                    linux.record(
                        inv, "a" * 64, ["1" * 64, "2" * 64, "3" * 64, "4" * 64],
                        {"clock_s": 1.5, "telemetry": bad_base, "resources": res},
                        [{"round": 1, "seek_ms": 40, "photo_switch_ms": 80, "zoom_ack_ms": 30,
                          "recovery_clock_s": 7.8, "resources": res}],
                        bad_final, res, True, created_at="2026-01-01T00:00:01Z",
                    )
            # IR-150: reject incomplete Linux platform inventory (missing pkg_config_*).
            incomplete_env = dict(inv["observed"], pkg_config_vulkan=None)
            incomplete_inv = linux.platform["record"](
                session, incomplete_env, "0" * 40, False, "2026-01-01T00:00:00Z"
            )
            with self.assertRaises(linux.InvalidMeasurement):
                linux.record(
                    incomplete_inv, "a" * 64, ["1" * 64, "2" * 64, "3" * 64, "4" * 64],
                    {"clock_s": 1.5, "telemetry": tel_base, "resources": res},
                    [{"round": 1, "seek_ms": 40, "photo_switch_ms": 80, "zoom_ack_ms": 30,
                      "recovery_clock_s": 7.8, "resources": res}],
                    tel_final, res, True, created_at="2026-01-01T00:00:01Z",
                )
        with unittest.mock.patch.object(linux.sys, "platform", "darwin"):
            with self.assertRaises(linux.InvalidMeasurement):
                linux.capture(Path("iris"), "linux-wayland")

    def test_inventory_at_rejects_incomplete_exit_code_one(self):
        inv = self._complete_inventory("linux-x11")
        completed = unittest.mock.Mock(returncode=1, stdout=json.dumps(inv).encode("utf-8"))
        with unittest.mock.patch.object(linux.subprocess, "run", return_value=completed):
            with self.assertRaises(linux.InvalidMeasurement):
                linux.inventory_at(Path("/tmp"), "linux-x11", {})
        ok = unittest.mock.Mock(returncode=0, stdout=json.dumps(inv).encode("utf-8"))
        with unittest.mock.patch.object(linux.subprocess, "run", return_value=ok):
            self.assertEqual(linux.inventory_at(Path("/tmp"), "linux-x11", {})["target"], "linux-x11")

    def test_pressure_probe_uses_snapshot_description_and_toggle_do_action(self):
        # IR-149: verify PressureProbe never calls nonexistent self.tree() or Value.Text,
        # reads Accessible.Description, invokes Action.DoAction on TOGGLE, pauses before seek,
        # cycles through RG/GB/BR photos, and verifies playback clock advances after photo return.
        self.assertFalse(hasattr(linux.PressureProbe, "tree"))
        stats_reads = [0]
        events = []

        class FakeNode:
            def __init__(self, path, role, aid, desc=""):
                self.path = path
                self.role = role
                self.aid = aid
                self.description = desc

        stats_text_1 = (
            "窗口接收 24 帧\n丢帧 VO 0 / 解码 0\n音频输出 活跃 · 音画差 -4 ms\n"
            "预览队列 活跃 0 / 待处理 0\n活动纹理 1（画面 1 / 缩略图 0）"
        )
        stats_text_2 = stats_text_1.replace("24 帧", "88 帧")

        probe = object.__new__(linux.PressureProbe)
        probe.player = unittest.mock.Mock(pid=4242)
        probe.display = unittest.mock.Mock()
        probe.display.visible.return_value = True
        probe.focus = None
        stats_visible = [False]
        current_value = [1.5]
        slider_node = FakeNode("/slider", linux.ax.SLIDER, "position")
        palette_btn = FakeNode("/palette", linux.ax.BUTTON, "open-palette")
        palette_row = FakeNode("/palette-row", linux.ax.BUTTON, "palette-toggle_stats_hud")
        actual_toggle = FakeNode("/actual", linux.gallery["TOGGLE"], "photo-actual")
        zoom_btn = FakeNode("/zoom", linux.ax.BUTTON, "photo-zoom")
        image_node = FakeNode("/image", linux.gallery["IMAGE"], "photo-image")
        play_btn = FakeNode("/play", linux.ax.BUTTON, "transport")

        def fake_snapshot():
            nodes = {"/palette-row": palette_row}
            if stats_visible[0]:
                desc = stats_text_1 if stats_reads[0] == 0 else stats_text_2
                nodes["/stats"] = FakeNode("/stats", 0, "media-statistics", desc)
            return unittest.mock.Mock(nodes=nodes)

        def fake_property(node, iface, prop):
            # Must NEVER touch nonexistent AT-SPI Value.Text.
            self.assertFalse(iface == "Value" and prop == "Text")
            if iface == "Accessible" and prop == "AccessibleId":
                return node.aid
            if iface == "Accessible" and prop == "Description":
                return node.description
            if iface == "Value" and prop == "CurrentValue":
                return current_value[0]
            raise AssertionError(f"unexpected property: {iface}.{prop}")

        def fake_click(node):
            # Mirror ax.Probe.click: reject non-BUTTON nodes (e.g. TOGGLE).
            self.assertEqual(node.role, linux.ax.BUTTON)
            events.append(("click", node.aid))
            if node is palette_row:
                stats_visible[0] = not stats_visible[0]
                if not stats_visible[0]:
                    stats_reads[0] += 1
            elif node is play_btn:
                current_value[0] += 0.3

        def fake_call(node, iface, method, reply, args="()"):
            events.append(("call", node.aid, iface, method))
            return True

        def fake_slider(identity, value, write=False):
            events.append(("slider", identity, value, write))
            if write:
                current_value[0] = float(value)
            return slider_node

        def fake_control(identity, name, role=linux.ax.BUTTON):
            if identity == "open-palette":
                return palette_btn
            if identity == "photo-zoom":
                return zoom_btn
            if identity == "transport":
                return play_btn
            if identity == "position":
                return slider_node
            return FakeNode("/ctrl", role, identity)

        def fake_special(identity, name, role, pressed=None):
            if identity == "photo-image":
                return image_node
            return actual_toggle

        probe.snapshot = fake_snapshot
        probe.property = fake_property
        probe.click = fake_click
        probe.call = fake_call
        probe.guard = lambda node=None: None
        probe.wait = lambda step, fn: fn()
        probe.pause = lambda: events.append(("pause",))
        probe.slider = fake_slider
        probe.control = fake_control
        probe.special = fake_special
        probe.key = lambda *k: events.append(("key", *k))
        probe.retired = lambda node: events.append(("retired", node.aid))
        probe.shutdown = lambda: events.append(("shutdown",))

        seen_photos = []

        def fake_photo_visible(display, pair):
            seen_photos.append(pair)
            return True

        with (
            unittest.mock.patch.object(linux, "_photo_visible", side_effect=fake_photo_visible),
            unittest.mock.patch.object(
                linux, "sample_process", return_value={"rss_bytes": 10_000, "threads": 4, "fds": 12}
            ),
        ):
            baseline, results, final_tel, _ = probe.exercise(3)

        self.assertEqual(events[0], ("pause",))
        self.assertEqual(seen_photos, ["RG", "GB", "BR"])
        self.assertEqual(len(results), 3)
        self.assertEqual(baseline["telemetry"]["received_frames"], 24)
        self.assertEqual(final_tel["received_frames"], 88)
        self.assertIn(("call", "photo-actual", "Action", "DoAction"), events)
        self.assertIn(("shutdown",), events)

    def test_require_ordinary_binary_rejects_devtools_build(self):
        devtools = unittest.mock.Mock(returncode=0, stderr="")
        with unittest.mock.patch.object(linux.subprocess, "run", return_value=devtools):
            with self.assertRaises(linux.InvalidMeasurement):
                linux._require_ordinary_binary(Path("/bin/iris"), Path("/tmp"), {})
        ordinary = unittest.mock.Mock(returncode=2, stderr="usage: iris [options]\n")
        with unittest.mock.patch.object(linux.subprocess, "run", return_value=ordinary):
            linux._require_ordinary_binary(Path("/bin/iris"), Path("/tmp"), {})


if __name__ == "__main__":
    unittest.main()
