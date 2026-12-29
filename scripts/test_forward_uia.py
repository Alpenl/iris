"""Independent offline failures for the ordinary Windows forwarding probe."""
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch

if __package__:
    from . import probe_forward_uia as probe
else:
    import probe_forward_uia as probe


PAIR = """42 501 normal 0 5 8.100/90.000
42 502 normal 0 56 0.000/50.000
42 502 normal 1 1630 1.500/50.000
42 501 normal 1 1660 9.900/90.000
"""
FIRST = """42 501 normal 0 10 0.900/90.000
42 501 normal 1 1610 2.700/90.000
"""
PRIVATE = """47 507 private 0 2 0.300/30.000
47 507 private 1 1618 1.800/30.000
"""


class ForwardUIA(unittest.TestCase):
    def test_two_distinct_live_windows_require_one_owner_and_advancing_clocks(self):
        first = probe.validate(42, (90,), FIRST)
        self.assertEqual(first, {90: (501, 2.7)})
        current = probe.validate(42, (90, 50), PAIR, first)
        self.assertEqual(current, {90: (501, 9.9), 50: (502, 1.5)})
        self.assertEqual(probe.validate(47, (30,), PRIVATE), {30: (507, 1.8)})
        for row in PAIR.splitlines(True):
            for changed in ("", row * 2, row.replace("42 ", "43 ", 1)):
                with self.subTest(line=row, edit=changed), self.assertRaises(RuntimeError):
                    probe.validate(42, (90, 50), PAIR.replace(row, changed), first)
        for old, new in [
            ("501", "503"), ("502", "501"), ("502", "0"), ("502", "-9"),
            ("normal", "private"), ("50.000", "90.000"), ("50.000", "50.130"),
            ("8.100", "0.000"), ("9.900", "8.100"), ("1.500", "0.000"),
            ("1.500", "17.000"), ("1.500", "NaN"), ("0.000/", "-0.200/"),
            ("1630", "103"), ("1630", "11001"), ("1630", "12"), ("normal 1", "normal 0"),
        ]:
            with self.subTest(change=new), self.assertRaises(RuntimeError):
                probe.validate(42, (90, 50), PAIR.replace(old, new), first)
        for output in (PRIVATE.replace("private", "normal"), PRIVATE + FIRST, "", PRIVATE + "extra\n"):
            with self.assertRaises(RuntimeError):
                probe.validate(47, (30,), output)

    def test_synthetic_media_are_distinguishable_even_without_a_single_item_queue_banner(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            paths = probe.make_inputs(root)
            self.assertEqual(len(set(paths)), 3)
            self.assertIn(" ", paths[1].name)
            self.assertFalse(paths[1].name.isascii())
            for path, denominator in zip(paths, (9, 5, 3), strict=True):
                self.assertEqual(path.parent, root / "media")
                header, data = path.read_bytes().split(b"\n", 1)
                self.assertIn(f" F10:{denominator} ".encode(), header)
                self.assertEqual(data.count(b"FRAME\n"), 100)
                self.assertEqual(len(data), (6 + 96 * 64 * 3 // 2) * 100)
            before = [p.read_bytes() for p in paths]
            with self.assertRaises(FileExistsError):
                probe.make_inputs(root)
            self.assertEqual(before, [p.read_bytes() for p in paths])

    def test_non_windows_fails_before_creating_children(self):
        with patch.object(probe.sys, "platform", "linux"), patch.object(probe.subprocess, "Popen") as spawn:
            with self.assertRaisesRegex(RuntimeError, "Windows"):
                probe.run(Path("missing.exe"))
            spawn.assert_not_called()

    def test_reader_never_searches_the_desktop_or_sends_input(self):
        script = probe.UIA
        for anchor in ("GetProcessById([int]$env:IRIS_UIA_PID)", "$player.Threads",
                       "EnumThreadWindows(tid", "GetWindowThreadProcessId(hwnd, out owner)",
                       "owner == pid && IsWindowVisible(hwnd)", "!IsIconic(hwnd)",
                       "$node.Current.ProcessId -ne $player.Id", "$player.HasExited",
                       "$close -notin $frames", "$frames.Count -gt $expected",
                       "$nodes.Count -gt 1", "RangeValuePattern", "WindowPattern",
                       "'launch-mode'", "'position'", "'transport'",
                       "Assert-Owner $close $window\n        $peer.Close()"):
            self.assertIn(anchor, script)
        self.assertEqual(script.count(".Close()"), 1)
        self.assertNotRegex(script, r"EnumWindows|GetDesktopWindow|FindWindow|SetFocus|SendKeys|"
                                    r"SetForegroundWindow|PostMessage|CopyFromScreen|Invoke-Expression|"
                                    r"RootElement|Start-Process|Stop-Process|Get-Process")

    def _exercise(self, fault=None):
        with tempfile.TemporaryDirectory() as temp:
            self._trial(Path(temp).resolve(), fault)

    def _trial(self, root, fault):
        binary = root / "ordinary.exe"
        parent = root / "普通资料"
        ordinary = root / "media" / "原窗 A.y4m"
        forwarded = root / "media" / "转发 媒体 #2.y4m"
        private = root / "media" / "私密 C.y4m"
        selection = ["--profile-dir", parent]
        env = probe.restart.environment("windows", root, {"SYSTEMROOT": "system", "IRIS_DATA_DIR": "foreign"})
        self.assertNotIn("IRIS_DATA_DIR", env)
        for key in ("HOME", "USERPROFILE", "TMP", "LOCALAPPDATA"):
            self.assertEqual(env[key], str(root))
        probes = [
            (42, 1, 0, FIRST),
            (42, 1, 0, FIRST.replace("2.700", "4.500").replace("0.900", "2.700")),
            (47, 1, 0, PRIVATE),
            (42, 1, 0, FIRST.replace("2.700", "6.300").replace("0.900", "4.500")),
            (47, 1, 507, "47 507 closed\n"),
            (42, 2, 0, PAIR),
            (42, 2, 502, "42 502 closed\n"),
            (42, 1, 0, FIRST.replace("2.700", "12.600").replace("0.900", "10.800")),
            (42, 1, 501, "42 501 closed\n"),
        ]
        commands = [
            (["--probe-video"], False, b"usage: iris [--check-startup]"),
            ([*selection, "--init-profile"], True, b"iris-next: profile initialized\n"),
            (selection, False, b"selected profile already in use"),
            ([*selection, "--verify-profile"], False, b"selected profile already in use"),
            ([*selection, "--private-window", "--", private], False, b"usage: iris (--profile-dir PARENT"),
            ([*selection, "--verify-profile", "--", private], False, b"usage: iris (--profile-dir PARENT"),
            ([*selection, "--", forwarded], True, b""),
            ([*selection, "--verify-profile"], True, b"iris-next: profile verified\n"),
        ]
        self.started = []
        self.controls = []

        def spawn(argv, **kw):
            self.assertEqual((kw["cwd"], kw["env"]), (root, env))
            self.assertEqual(argv[0], binary)
            args = [*selection, "--", ordinary] if not self.started else ["--private-window", "--", private]
            self.assertEqual(argv[1:], args)
            proc = MagicMock()
            proc.pid = 42 if not self.started else 47
            proc.returncode = None
            proc.poll.side_effect = lambda: proc.returncode

            def wait(timeout):
                self.assertLessEqual(timeout, 8)
                proc.returncode = 0
                return 0

            proc.wait.side_effect = wait
            self.started.append(proc)
            return proc

        def command(argv, **kw):
            self.assertEqual((kw["cwd"], kw["env"]), (root, env))
            self.assertEqual(argv[0], binary)
            self.assertEqual(kw["timeout"], 15)
            expected, ok, text = commands.pop(0)
            self.assertEqual(argv[1:], expected)
            if expected == ["--probe-video"] and fault == "devtools":
                text = b"the video probe requires its synthetic clip"
            if "--init-profile" in expected:
                selected = parent / "iris-next"
                selected.mkdir(parents=True)
                (selected / "profile.id").write_bytes(b"generated")
            if expected == selection and fault == "empty":
                ok, text = True, b""
            if "--verify-profile" in expected and not ok and fault == "wrong conflict":
                text = b"some other error"
            if "--verify-profile" in expected and private in expected and fault == "verify opened":
                ok, text = True, b""
            if "--private-window" in expected and fault == "private accepted":
                ok, text = True, b""
            if forwarded in expected:
                self.assertIsNone(self.started[0].poll())
                self.assertEqual(self.started[1].poll(), 0)
                if fault == "busy":
                    ok, text = False, b"selected profile already in use"
                elif fault == "timeout":
                    raise subprocess.TimeoutExpired(["redacted"], timeout=15)
                elif fault == "media":
                    forwarded.write_bytes(b"unexpected replacement")
            return subprocess.CompletedProcess(argv, 0 if ok else 1, stdout=text if ok else b"",
                                               stderr=b"" if ok else b"iris-next-dev: " + text + b"\n")

        def read(argv, cwd, helper_env, timeout):
            self.assertEqual(argv[1:], ["-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", probe.UIA])
            self.assertEqual((cwd, timeout), (root, 20))
            pid, count, hwnd, report = probes.pop(0)
            expected = dict(env, IRIS_UIA_PID=str(pid), IRIS_UIA_COUNT=str(count), IRIS_UIA_CLOSE=str(hwnd))
            self.assertEqual(helper_env, expected)
            if hwnd:
                self.controls.append((pid, hwnd))
            if fault == "private badge" and report == PRIVATE:
                return report.replace("private", "normal")
            if fault == "owner died" and report == PAIR:
                self.started[0].returncode = 1
            if fault == "lost window" and hwnd == 502:
                return "42 501 closed\n"
            return report

        with (
            patch.object(subprocess, "Popen", side_effect=spawn),
            patch.object(subprocess, "run", side_effect=command),
            patch.object(probe.restart, "check_initialized", return_value=b"generated"),
            patch.object(probe.profile, "_command", side_effect=read),
        ):
            probe.Trial(binary, root, env).exercise()
        self.assertFalse(commands or probes)

    def test_real_driver_contract_expects_busy_and_one_acknowledged_gesture(self):
        self._exercise()
        self.assertEqual(self.controls, [(47, 507), (42, 502), (42, 501)])
        for proc in self.started:
            self.assertEqual(proc.poll(), 0)
            proc.kill.assert_not_called()

    def test_failures_abort_without_retrying_or_leaving_probe_children(self):
        for fault in ("devtools", "empty", "wrong conflict", "verify opened", "private accepted", "private badge",
                      "busy", "timeout", "owner died", "lost window", "media"):
            with self.subTest(fault=fault):
                with self.assertRaises((RuntimeError, subprocess.TimeoutExpired)):
                    self._exercise(fault)
                for proc in self.started:
                    self.assertIsNotNone(proc.poll())
                if fault == "devtools":
                    self.assertFalse(self.started)
                if fault == "private badge":
                    self.assertFalse(self.controls)
                    self.assertTrue(all(proc.kill.called for proc in self.started))
                if fault == "owner died":
                    self.started[0].kill.assert_not_called()
                    self.assertEqual(self.controls, [(47, 507)])


if __name__ == "__main__":
    unittest.main()
