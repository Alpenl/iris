"""Validate the probe's acceptance criteria offline. These tests do not open a window."""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import probe_native_window, probe_photo_window, probe_video
else:
    import probe_native_window, probe_photo_window, probe_video


def sample(*rows):
    return "".join(f"iris-probe: {row}\n" for row in rows)


class PhotoProbeTests(unittest.TestCase):
    def test_window_pixels_and_cleanup_must_all_match_in_order(self):
        # Fixed window samples, independent of the driver's expected palette.
        frames = [
            "single 255 0 0 255 0 255 0 0 255",
            "batch 255 0 0 255 0 255 0 0 255",
            "width 255 0 0 0 255 0 0 0 255",
            "drag 0 0 255 255 255 0 0 255 255",
            "zoom 0 0 255 255 255 0 255 255 0",
            "actual 255 0 255 255 0 255 255 0 255",
            "bottom 0 255 0 0 255 255 255 255 0",
            "second 255 0 255 255 0 0 0 0 255",
            "stale 255 0 255 255 0 0 0 0 255",
            "back 0 255 0 0 255 255 255 255 0",
            "reset 0 255 255 0 255 0 255 255 0",
        ]
        rows = ["photo " + row for row in frames] + ["shutdown finished"]
        good = sample(*rows)
        check = probe_photo_window.validate
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            check(0, good, "", root)
            for index, row in enumerate(rows):
                for replacement in ([], [row, row]):
                    with self.subTest(row=row), self.assertRaises(RuntimeError):
                        check(0, sample(*rows[:index], *replacement, *rows[index + 1:]), "", root)
            for bad in (
                good.replace("photo drag", "photo zoom"),
                good.replace("photo stale 255", "photo stale 0"),
                good.replace("photo back 0", "photo back -1"),
                good.replace("photo single 255", "photo single 256"),
                good + "iris-probe failed: late error\n",
            ):
                with self.assertRaises(RuntimeError):
                    check(0, bad, "", root)
            for code, text in ((1, ""), (0, "iris-next-dev: error"), (0, "iris-probe failed: timeout")):
                with self.assertRaises(RuntimeError):
                    check(code, good, text, root)
            (root / "iris-next-dev-leftover").mkdir()
            with self.assertRaises(RuntimeError):
                check(0, good, "", root)


class VideoProbeTests(unittest.TestCase):
    def test_timeout_reports_the_last_fixed_milestone_without_driver_or_profile_data(self):
        self.assertEqual(probe_video.last_milestone(None), "no milestone")
        with patch.object(probe_video.sys, "platform", "darwin"), \
             patch.object(probe_video, "make_clip"), \
             patch.object(probe_video.subprocess, "run") as run:
            run.side_effect = probe_video.subprocess.TimeoutExpired(
                ["iris", "/private/clip"], 35,
                output=sample("created", "injected surface loss", "output software /private/path").encode()
                + b"\xff\n", stderr=b"driver details",
            )
            with self.assertRaises(RuntimeError) as error:
                probe_video.run(Path(__file__), "loss")
            self.assertEqual(str(error.exception), "video probe timed out after 35s (injected surface loss)")

    def test_evidence_is_ordered_complete_and_checks_real_colors_and_teardown(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        marker = "orientation 2 253 0 253 244 0"
        rows = ["created", "red 253 46 0", marker, "output iosurface", "AXButton pressed", "paused once", "AX volume 37",
                "slider drag isolated", "AX position 3 to 1.5",
                "default speed 120 reset 100", "audio 2/2 speed 120 volume 37 seek +5", "AX modal", "overlay 16 17 19", "native composition committed and AX text verified", "blue 2 0 255",
                marker, "speed reset", "keyboard resumed once", "hold right 300 restored 100", "retired AX cancel rejected", "cancel restored focus",
                "ended progress 100", "AX replayed once", "reopened 253 46 0", marker,
                "output iosurface", "delayed release", "shutdown finished"]
        good = sample(*rows)
        self.assertEqual(probe_video.validate(0, good, "", root), "iosurface")
        software = good.replace("output iosurface", "output software")
        split = rows.index("reopened 253 46 0")
        loss = sample(
            *rows[:split],
            "injected surface loss",
            "software offer ready",
            marker,
            "recovered in place",
            rows[split],
            marker,
            "output software",
            *rows[split + 3:],
        )
        self.assertEqual(probe_video.validate(0, good, "", root, "iosurface"), "iosurface")
        self.assertEqual(probe_video.validate(0, software, "", root, "software"), "software")
        self.assertEqual(probe_video.validate(0, loss, "", root, "loss"), "iosurface -> software")
        # Loss mode must reject logs that skip the in-place software recovery offer/frame.
        shallow_loss = sample(*rows[:split], "injected surface loss", rows[split], marker, "output software", *rows[split + 3:])
        with self.assertRaises(RuntimeError):
            probe_video.validate(0, shallow_loss, "", root, "loss")
        release = sample(*rows[:split], "injected release failure", *rows[split:-2],
                         "AX release pending", *rows[-2:])
        self.assertEqual(probe_video.validate(0, release, "", root, "release"), "iosurface")
        # Default and release modes must reject silent full-software fallback (IR-155).
        release_software = release.replace("output iosurface", "output software")
        for bad_log, mode in [(software, None), (release_software, "release")]:
            with self.subTest(ir155_mode=mode), self.assertRaisesRegex(RuntimeError, "software fallback"):
                probe_video.validate(0, bad_log, "", root, mode)
        # Failure markers on stdout must be intercepted symmetrically with stderr (IR-155).
        for stdout_err in ("iris-probe failed: late error\n", "iris-next-dev: profile leak\n"):
            with self.subTest(stdout_err=stdout_err), self.assertRaises(RuntimeError):
                probe_video.validate(0, good + stdout_err, "", root)
        for end in [rows[-2:], [rows[-2], "AX release pending", rows[-1]],
                    ["AX release pending", "AX release pending", *rows[-2:]]]:
            incomplete = sample(*rows[:split], "injected release failure", *rows[split:-2], *end)
            with self.subTest(end=end), self.assertRaises(RuntimeError):
                probe_video.validate(0, incomplete, "", root, "release")
        with self.assertRaises(RuntimeError):
            probe_video.validate(0, release, "iris-probe failed: frame deadline", root, "release")
        for log, mode in [(good, "software"), (software, "iosurface"), (good, "loss"), (good, "release"),
                          (release, None), (loss, "release"), (release, "loss"),
                          (good.replace("iosurface", "unknown"), None), (loss, None),
                          (good.replace("iosurface", "software", 1), "iosurface"),
                          (loss.replace("output software", "output iosurface"), "loss")]:
            with self.subTest(mode=mode), self.assertRaises(RuntimeError):
                probe_video.validate(0, log, "", root, mode)
        for index, row in enumerate(rows):
            for mutated in [rows[:index] + rows[index + 1:], rows[:index] + [row] + rows[index:]]:
                with self.subTest(row=row), self.assertRaises(RuntimeError):
                    probe_video.validate(0, sample(*mutated), "", root)
        for before, after in [("red 253 46 0", "red 0 0 0"), ("red 253 46 0", "red 256 0 0"),
                              ("blue 2 0 255", "blue 250 0 0"), ("blue 2 0 255", "blue"),
                              ("overlay 16 17 19", "overlay 253 46 0"), ("overlay 16 17 19","overlay 0 0 0"),
                              (marker, "orientation 253 244 0 2 253 0"), (marker, "orientation 2 256 0 253 244 0"),
                              ("audio 2/2 speed 120 volume 37 seek +5", "audio 1/2 speed 120 volume 37 seek +5"),
                              ("audio 2/2 speed 120 volume 37 seek +5", "audio 2/2 speed 110 volume 37 seek +5"),
                              ("audio 2/2 speed 120 volume 37 seek +5", "audio 2/2 speed 120 volume 42 seek +5"),
                              ("default speed 120 reset 100", "default speed 102 reset 100"),
                              ("hold right 300 restored 100", "hold right 300 restored 300"),
                              ("ended progress 100", "ended progress 79"), ("AX replayed once", "AX replayed twice"),
                              ("reopened 253 46 0", "reopened 2 0 255"), ("AX volume 37", "volume 37"),
                              ("AX position 3 to 1.5", "AX position 8"), ("paused once", "paused twice"),
                              ("slider drag isolated", "drag received")]:
            with self.subTest(after=after), self.assertRaises(RuntimeError):
                probe_video.validate(0, good.replace(before, after), "", root)
        for code, diagnostics in [(101, ""), (0, "iris-probe failed: mismatch"), (0, "iris-next-dev: cleanup failed")]:
            with self.assertRaises(RuntimeError):
                probe_video.validate(code, good, diagnostics, root)
        (root / "iris-next-dev-abandoned").mkdir()
        with self.assertRaisesRegex(RuntimeError, "unreleased"):
            probe_video.validate(0, good, "", root)

    def test_no_cross_platform_credit(self):
        with patch.object(probe_video.sys, "platform", "linux"), self.assertRaisesRegex(RuntimeError, "macOS"):
            probe_video.run(Path("missing"))

    def test_run_summary_reports_observed_backend_explicitly(self):
        import io
        from contextlib import redirect_stdout
        marker = "orientation 2 253 0 253 244 0"
        good = sample(
            "created", "red 253 46 0", marker, "output iosurface", "AXButton pressed", "paused once",
            "AX volume 37", "slider drag isolated", "AX position 3 to 1.5",
            "default speed 120 reset 100", "audio 2/2 speed 120 volume 37 seek +5", "AX modal",
            "overlay 16 17 19", "native composition committed and AX text verified", "blue 2 0 255",
            marker, "speed reset", "keyboard resumed once", "hold right 300 restored 100",
            "retired AX cancel rejected", "cancel restored focus", "ended progress 100",
            "AX replayed once", "reopened 253 46 0", marker, "output iosurface",
            "delayed release", "shutdown finished",
        )
        completed = probe_video.subprocess.CompletedProcess(["iris"], 0, stdout=good, stderr="")
        out = io.StringIO()
        with (
            patch.object(probe_video.sys, "platform", "darwin"),
            patch.object(probe_video, "make_clip"),
            patch.object(probe_video.subprocess, "run", return_value=completed),
            redirect_stdout(out),
        ):
            probe_video.run(Path(__file__), None)
        self.assertIn("Verified macOS synthetic H.264 window (iosurface) and cleanup", out.getvalue())


class NativeWindowTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def test_two_windows_require_simultaneous_clocks_local_pause_and_post_close_progress(self):
        rows = ["backend linux-wayland software", "new window focused", "both clocks advanced",
                "second paused alone", "second advanced during first close",
                "first released, second advanced", "quit both windows", "shutdown finished"]
        validate = probe_native_window.validate
        good = sample(*rows)
        validate("linux-wayland", 0, good, "", self.root, two_windows=True)
        for backend in ("macos native", "windows hardware", "linux-x11 software"):
            validate(backend.split()[0], 0, good.replace("linux-wayland software", backend), "",
                     self.root, two_windows=True)
        for i, row in enumerate(rows):
            for bad in (rows[:i] + rows[i+1:], rows[:i] + [row] + rows[i:]):
                with self.subTest(row=row), self.assertRaises(RuntimeError):
                    validate("linux-wayland", 0, sample(*bad), "", self.root, two_windows=True)
        for wrong in (sample(*rows[::-1]), good.replace("linux-wayland", "macos"),
                      good.replace("second paused alone", "both paused")):
            with self.assertRaises(RuntimeError):
                validate("linux-wayland", 0, wrong, "", self.root, two_windows=True)
        with self.assertRaises(RuntimeError):
            validate("linux-wayland", 0, good, "", self.root)
        with self.assertRaises(RuntimeError):
            validate("linux-wayland", 0, good, "iris-probe failed: late command", self.root, two_windows=True)
        (self.root / "iris-next-dev-orphan").mkdir()
        with self.assertRaisesRegex(RuntimeError, "unreleased"):
            validate("linux-wayland", 0, good, "", self.root, two_windows=True)

    def test_macos_dual_window_probe_uses_its_own_home_and_no_inherited_control(self):
        env = probe_native_window.environment("macos", self.root, {"HOME": "/real", "IRIS_CONTROL": "private"})
        self.assertEqual(Path(env["HOME"]), self.root)
        self.assertNotIn("IRIS_CONTROL", env)
        self.assertNotIn("XDG_SESSION_TYPE", env)
        with patch.object(probe_native_window.sys, "platform", "darwin"), self.assertRaises(RuntimeError):
            probe_native_window.run(Path("missing"), "macos", False)

    def test_fault_trial_requires_the_detector_and_the_repairs_in_sequence(self):
        checks = [
            "seed 2530 retained entity detected and released",
            "seed 2530 unnamed button rejected and restored",
            "seed 2530 late click rejected and fresh click accepted",
        ]
        def evidence(events):
            return sample("backend macos native", *events,
                          "new window focused", "both clocks advanced", "second paused alone",
                          "second advanced during first close", "first released, second advanced",
                          "quit both windows", "shutdown finished")
        def verify(events, **options):
            probe_native_window.validate("macos", 0, evidence(events), "", self.root, **options)
        verify(checks, two_windows=True, check_faults=True)
        for wrong in [[], checks[::-1], checks * 2, [row.replace("2530", "0") for row in checks],
                      *[checks[:i] + checks[i+1:] for i in range(len(checks))]]:
            with self.subTest(events=wrong), self.assertRaises(RuntimeError):
                verify(wrong, two_windows=True, check_faults=True)
        with self.assertRaises(RuntimeError):
            verify(checks, two_windows=True)
        with self.assertRaises(RuntimeError):
            verify(checks, check_faults=True)

    def test_wrong_backend_frame_focus_timeout_or_missing_shutdown_cannot_pass(self):
        rows = ["backend linux-wayland software", "red frame 253 46 0", "paused once", "blue frame 2 0 255",
                "time field caret queried", "keyboard focus restored", "resumed once", "shutdown finished"]
        good = sample(*rows)
        validate = probe_native_window.validate
        validate("linux-wayland", 0, good, "", self.root)
        for session in ("linux-x11", "windows"):
            with self.assertRaises(RuntimeError):
                validate(session, 0, good, "", self.root)
            validate(session, 0, good.replace("linux-wayland software", session + " hardware"), "", self.root)
        for i, row in enumerate(rows):
            for malformed in (rows[:i] + rows[i + 1:], rows[:i] + [row] + rows[i:]):
                with self.subTest(row=row), self.assertRaises(RuntimeError):
                    validate("linux-wayland", 0, sample(*malformed), "", self.root)
        for broken in ("headless", "linux-x11 software", "linux-wayland unavailable", "windows hardware"):
            with self.assertRaises(RuntimeError):
                validate("linux-wayland", 0, good.replace("linux-wayland software", broken), "", self.root)
        for before, after in [("253 46 0", "2 0 255"), ("2 0 255", "256 0 90"), ("2 0 255", "0 0 0"),
                              ("paused once", "paused twice"), ("time field caret queried", "time field focused"),
                              ("keyboard focus restored", "only focused")]:
            with self.assertRaises(RuntimeError):
                validate("linux-wayland", 0, good.replace(before, after), "", self.root)
        for code, error in [(1, ""), (0, "iris-probe failed: timed out"), (0, "iris-next-dev: failed")]:
            with self.assertRaises(RuntimeError):
                validate("linux-wayland", code, good, error, self.root)
        (self.root / "iris-next-dev-left-behind").mkdir()
        with self.assertRaises(RuntimeError):
            validate("linux-wayland", 0, good, "", self.root)

    def test_isolated_display_and_profile(self):
        inherited = {"HOME": "/real", "IRIS_CONTROL": "x", "IRIS_SETTINGS": "x", "IRIS_DATA_DIR": "x",
                     "IRIS_TEST_VAULT": "x", "GPUI_HEADLESS": "1", "WAYLAND_SOCKET": "2",
                     "DISPLAY": ":98", "WAYLAND_DISPLAY": "wayland-97", "XDG_RUNTIME_DIR": str(self.root)}
        for session, picked, excluded in [("linux-x11", "DISPLAY", "WAYLAND_DISPLAY"),
                                           ("linux-wayland", "WAYLAND_DISPLAY", "DISPLAY")]:
            env = probe_native_window.environment(session, self.root, inherited)
            self.assertEqual(env[picked], inherited[picked])
            self.assertEqual(Path(env["HOME"]), self.root)
            self.assertNotIn(excluded, env)
            self.assertNotIn("WAYLAND_SOCKET", env)
            self.assertNotIn("GPUI_HEADLESS", env)
            self.assertFalse(any(key.startswith("IRIS_") for key in env))
            with self.assertRaises(RuntimeError):
                probe_native_window.environment(session, self.root, {excluded: "not-the-requested-display"})
        win = probe_native_window.environment("windows", self.root, inherited)
        for key in ("TMP", "TEMP", "USERPROFILE", "APPDATA", "LOCALAPPDATA"):
            self.assertTrue(Path(win[key]).is_relative_to(self.root))
        with patch.object(probe_native_window.sys, "platform", "darwin"), self.assertRaises(RuntimeError):
            probe_native_window.run(Path("missing"), "linux-x11", False)

    def test_linux_probe_uses_only_the_verified_sdk_for_its_player(self):
        choose = probe_native_window.linux_player_environment
        env = {"PATH": "/usr/bin", "DISPLAY": ":99"}
        self.assertEqual(choose(self.root, env, None), env)
        lib = self.root / "test sdk"
        lib.mkdir()
        selected = lib / "libmpv.so"
        selected.touch()
        other = (self.root / "libmpv.so.2")
        other.touch()
        for override in ("relative", str(lib) + ":/tmp", str(lib) + ";/tmp", str(self.root)):
            with self.subTest(override=override), self.assertRaises(RuntimeError):
                choose(self.root, env, override)
        with patch.object(probe_native_window.subprocess, "run") as ldd:
            report = ldd.return_value
            report.returncode = 0
            report.stdout = f"\tlibmpv.so.2 => {selected} (0x7890)\n"
            player = choose(self.root, env, str(lib))
            self.assertEqual(player["LD_LIBRARY_PATH"], str(lib.resolve()))
            self.assertNotIn("LD_LIBRARY_PATH", env)
            self.assertEqual(ldd.call_args.kwargs["env"]["LD_LIBRARY_PATH"], str(lib.resolve()))
            for code, text in [
                (0, ""), (0, "libmpv.so.2 => not found"),
                (0, f"libmpv.so.2 => {other} (0x1234)"),
                (0, report.stdout + "libfoo.so.1 => not found\n"),
                (1, report.stdout),
            ]:
                report.returncode, report.stdout = code, text
                with self.assertRaises(RuntimeError) as error:
                    choose(self.root, env, str(lib))
                self.assertNotIn(str(lib), str(error.exception))

    def test_fixture_keeps_exactly_one_red_and_one_blue_interval(self):
        path = self.root / "plate.y4m"
        probe_native_window.write_clip(path)
        header, frames = path.read_bytes().split(b"\n", 1)
        self.assertIn(b"W96 H64 F10:1", header)
        values = frames.split(b"FRAME\n")
        self.assertEqual(values[0], b"")
        self.assertEqual(len(values), 101)
        for i, frame in enumerate(values[1:]):
            self.assertEqual(len(frame), 96 * 64 * 3 // 2)
            yuv = (frame[0], frame[6144], frame[7680])
            self.assertEqual(yuv, (81, 90, 240) if i < 50 else (41, 240, 110))

    def test_nested_compositor_cleaned_after_failed_player_and_failed_start(self):
        with patch.dict(probe_native_window.os.environ, {"DISPLAY": ":98"}, clear=True), \
             patch.object(probe_native_window.subprocess, "Popen") as popen, \
             patch.object(Path, "is_socket", return_value=True) as ready:
            process = popen.return_value.__enter__.return_value
            process.poll.return_value = None
            with self.assertRaisesRegex(RuntimeError, "player failed"):
                with probe_native_window.weston(self.root) as inherited:
                    child = probe_native_window.environment("linux-wayland", self.root, inherited)
                    self.assertNotIn("DISPLAY", child)
                    self.assertEqual(child["WAYLAND_DISPLAY"], "wayland-iris")
                    self.assertEqual(Path(child["XDG_RUNTIME_DIR"]), self.root)
                    raise RuntimeError("player failed")
            process.terminate.assert_called_once()
            process.wait.assert_called_once_with(timeout=4)
            ready.return_value = False
            process.poll.return_value = 1
            with self.assertRaisesRegex(RuntimeError, "no Weston session"):
                with probe_native_window.weston(self.root):
                    self.fail("player launched without a compositor")

    def test_linux_ci_requires_separate_window_launches_and_real_libraries(self):
        pipeline = (Path(__file__).resolve().parents[1] / ".github/workflows/check.yml").read_text(encoding="utf-8")
        linux = pipeline.split("\n  linux-native:", 1)[1].split("\n  macos:", 1)[0]
        for token in ("mesa-vulkan-drivers", "xvfb", "weston", "dbus-run-session", "ldd target/debug/iris",
                      "cargo build --locked -p iris --features iris/devtools", "scripts/dev.py test playback --bin target/debug/iris",
                      "--session linux-wayland --weston", "--session linux-x11"):
            self.assertIn(token, linux)
        # Audio-only WebDAV playback needs a clocked AO even in a headless job.
        before, after = linux.split("cargo test --locked -p iris -p iris-media -p iris-mpv")
        for token in ("pulseaudio-utils", "PULSE_RUNTIME_PATH=", "module-native-protocol-unix",
                      "module-null-sink sink_name=iris_ci", "pactl get-default-sink",
                      "IRIS_TEST_SYSTEM_AUDIO=1", "PULSE_SERVER="):
            self.assertIn(token, before)
        self.assertIn("pactl exit", after)
        self.assertNotIn("--skip", linux)
        self.assertEqual(linux.count("xvfb-run -a -e /dev/stderr"), 2)
        self.assertNotIn("continue-on-error", linux)
        windows = pipeline.split("\n  windows:", 1)[1]
        self.assertLess(windows.index("windows_dependencies("),
                        windows.index("cargo build --locked -p iris --features iris/devtools"))


if __name__ == "__main__":
    unittest.main()
