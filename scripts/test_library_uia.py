"""Offline counterexamples for the ordinary Windows library UIA driver."""
from pathlib import Path
import re
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch

if __package__:
    from . import probe_library_uia as probe
else:
    import probe_library_uia as probe


RECORDS = ("library-item-56", "library-item-97")
STAGES = ("create", "reopen", "recover")


def report(stage, pid=42):
    return "".join(f"{pid} {line}\n" for line in probe.expected(stage, RECORDS))


class LibraryUIA(unittest.TestCase):
    def test_input_directory_excludes_unselected_sibling_and_anchor(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            anchor = probe.make_inputs(root)
            for leaf in ("Desktop", "Documents"):
                self.assertEqual(list((root / leaf).iterdir()), [])
            album = root / "media" / "album"
            self.assertEqual(anchor, root / "media" / "anchor.y4m")
            self.assertEqual({path.relative_to(root) for path in root.rglob("*") if path.is_file()}, {
                Path("media/album/A.png"), Path("media/album/B.png"), Path("media/other/A.png"),
                Path("media/anchor.y4m"),
            })
            first, second = ((album / name).read_bytes() for name in ("A.png", "B.png"))
            self.assertTrue(anchor.read_bytes().startswith(b"YUV4MPEG2 W96 H64 F10:1 "))
            self.assertTrue(first.startswith(b"\x89PNG\r\n\x1a\n"))
            self.assertNotEqual(first, second)
            self.assertEqual((root / "media/other/A.png").read_bytes(), second)
            with self.assertRaises(FileExistsError):
                probe.make_inputs(root)
            self.assertEqual((album / "A.png").read_bytes(), first)

    def test_every_event_is_required_once_in_order_for_its_owner(self):
        records = None
        for stage, count in zip(STAGES, (65, 36, 43), strict=True):
            lines = report(stage).splitlines(keepends=True)
            self.assertEqual(len(lines), count)
            self.assertEqual(lines[2], "42 position ControlType.Slider 播放进度 0/1.5/10\n")
            self.assertEqual(lines[-1], "42 nodes removed\n")
            self.assertEqual(lines.count("42 same paused clip\n"), {"create": 3, "reopen": 4, "recover": 2}[stage])
            self.assertEqual(lines.count("42 folder owned verified\n"), int(stage != "reopen"))
            self.assertEqual(probe.validate(42, stage, report(stage), records), RECORDS)
            for i, line in enumerate(lines):
                for edit in ("", line * 2, line.replace("42 ", "43 ", 1)):
                    wrong = "".join(lines[:i] + [edit] + lines[i+1:])
                    with self.subTest(stage=stage, index=i, edit=edit), self.assertRaises(RuntimeError):
                        probe.validate(42, stage, wrong, records)
            for changed in (lines[::-1], [lines[1], lines[0], *lines[2:]], [*lines, "data\n"]):
                with self.assertRaises(RuntimeError):
                    probe.validate(42, stage, "".join(changed), records)
            records = RECORDS
        for bad in (True, 0, -3, "42"):
            with self.assertRaises(RuntimeError):
                probe.validate(bad, "create", report("create"))
        with self.assertRaises(RuntimeError):
            probe.validate(42, "unknown", report("create"))
        for invalid in (None, (), ("library-item-0", "library-item-97"), ("x", "y"), (RECORDS[0],) * 2):
            with self.assertRaises(RuntimeError):
                probe.validate(42, "reopen", report("reopen"), invalid)

    def test_stale_controls_focus_duplicates_owner_denials_and_real_open(self):
        for stage, old, new in [
            ("create", "library-item-97", "library-item-56"),
            ("create", "retired confirm rejected", "retired confirm accepted"),
            ("create", "取消并返回资料库 focus=True", "取消并返回资料库 focus=False"),
            ("create", "status two-reviewed", "status one-reviewed"),
            ("create", "1. A.png|2. A.png|3. B.png", "1. A.png|2. B.png|3. B.png"),
            ("create", "1. A.png|2. B.png|3. A.png", "1. A.png|2. A.png|3. B.png"),
            ("create", "列表项目 focus=1", "列表项目 focus=0"),
            ("create", "retired slot rejected", "retired slot accepted"),
            ("create", "retired move rejected", "retired slot rejected"),
            ("reopen", "library-item-56", "library-item-38"),
            ("reopen", "失联或未授权 · 3. A.png", "3. A.png"),
            ("reopen", "status playlist-denied", "status playlist-open"),
            ("reopen", "status library-denied", "status library-open"),
            ("reopen", "失联 · 收藏 · A.png", "失联 · A.png"),
            ("reopen", "status offline", "status cancelled"),
            ("recover", "失联 · B.png", "B.png"),
            ("recover", "1. A.png|2. B.png|3. A.png", "1. A.png|2. B.png|3. B.png"),
            ("recover", "全部 focus=0", "全部 focus=1"),
            ("recover", "2/3  已选媒体  A.png", "3/3  已选媒体  B.png"),
            ("recover", "480 × 2400", "32 × 24"),
        ]:
            with self.subTest(stage=stage, old=old):
                actual = report(stage)
                self.assertIn(old, actual)
                previous = None if stage == "create" else RECORDS
                with self.assertRaises(RuntimeError):
                    probe.validate(42, stage, actual.replace(old, new), previous)

    def test_picker_binds_only_the_unique_live_win32_controls_in_our_direct_modal(self):
        for expected in (
            "IntPtr popup = GetForegroundWindow()", "Active(popup, pid)", "GetWindow(popup, 4) == main",
            "GetWindowThreadProcessId(hwnd, out owner) != 0 && owner == pid", "Ours(main, pid)",
            "GetLastActivePopup(main) == popup", "!IsWindowEnabled(main)", "IsWindowEnabled(popup)",
            'IsWindowVisible(popup)', 'Kind(popup, "#32770")', "popup != IntPtr.Zero && Picker(main, pid) == popup",
            "Ours(child, pid) && IsChild(popup, child) && GetDlgCtrlID(child) == id",
            "IsWindowVisible(child) && IsWindowEnabled(child) && Kind(child, kind)",
            'Control(child, 1, "Button")', 'Control(child, 1152, "Edit")',
            "if (ok != IntPtr.Zero) invalid = true", "if (field != IntPtr.Zero) invalid = true",
            "GetWindowLongW(field, -16) & 0x800", "ok != button || field != edit", "!EqualsText(ok, prompt)",
            "result.ToInt64() == expected.Length && buffer.ToString() == expected", "expected.Length + 2",
            "thread != 0 && owner == pid && GetGUIThreadInfo(thread, ref data)",
            "data.active == popup && data.focus == edit && Live()",
        ):
            self.assertIn(expected, probe.PICKER_API)
        for expected in (
            "$dialog.Current.ClassName -cne '#32770'", "$dialog.Current.ProcessId -ne $player.Id",
            "[IrisProbe.Window]::Picker($handle, $player.Id)", "$dialog.Current.NativeWindowHandle",
            "$env:TEMP -ine $env:USERPROFILE", "iris-library-uia-", "ReparsePoint", "DriveType",
            "GetFileSystemEntries($album).Length -ne 2", "'将此文件夹的媒体加入资料库'",
            "$picker.Same($prior.controls)", "Compare($prior.frame, $dialog)", "if ($issue -ceq 'ambiguous')",
        ):
            self.assertIn(expected, probe.PICKER)
        for unsafe in ("Send-IrisKey", "PostKey", "ListKey", "SendKeys", "PostMessage", "SendInput",
                       "RootElement", "GetDesktopWindow", "SetForegroundWindow", "Clipboard", "Start-Sleep",
                       "EnumWindows", "AttachThreadInput", "GetWindowText", "SetWindowText", "WM_KEY"):
            self.assertNotIn(unsafe, probe.PICKER + probe.PICKER_API)

    def test_picker_checks_focus_and_exact_path_before_the_single_targeted_confirmation(self):
        block = probe.PICKER
        discover, pin, locked = block.partition("$picker = $pinned.controls")
        self.assertTrue(pin)
        self.assertNotIn("::Picker(", locked)
        self.assertNotIn("::Bind(", locked)
        for action in ("Focus()", "Write($album)", "Accept($album)"):
            self.assertNotIn("$picker." + action, discover)
            self.assertEqual(locked.count("$picker." + action), 1)
        cursor = 0
        for step in (
            "Assert-Picker 'focus'", "$picker.Focus()", "$field = Wait-Iris 'folder-focus'", "Read-FolderField",
            "Assert-Album",
            "Assert-Picker 'write'", "$picker.Write($album)", "Assert-Picker 'readback'",
            "$picker.Matches($album)", "$picker.Modified()", "$entry = Read-FolderField", "Compare($field, $entry)",
            ".Current.Value -ceq $album", "Assert-Album", "Assert-Picker 'invoke'", "$picker.Accept($album)",
            "'folder-closed'", "$picker.Closed()", "Assert-IrisOwner $window", "folder owned verified",
        ):
            cursor = locked.index(step, cursor) + len(step)
        field = block.partition("function Read-FolderField($phase) {")[2].partition("function Add-Album {")[0]
        for check in ("$picker.Focused()", "$element::HasKeyboardFocusProperty", "$dialog.FindAll($scope, $focus)",
                      "$peers.Count -ne 1", "$info.ProcessId -ne $player.Id", "$types::ListItem", "folder-$phase-address",
                      "$info.AutomationId -ceq '41477'", "$info.ControlType -ne $types::Edit",
                      "$info.NativeWindowHandle -notin 0,$picker.Edit.ToInt64()", "$info.HasKeyboardFocus",
                      "$info.IsKeyboardFocusable", "$info.IsEnabled", "!$info.IsOffscreen"):
            self.assertIn(check, field)
        self.assertNotIn("::FocusedElement", block)
        self.assertIn("$info.ControlType -eq $types::Pane", field)
        self.assertIn("Read-FolderField 'pre'", locked)
        self.assertIn("Read-FolderField 'post'", locked)
        self.assertIn("[long]$info.NativeWindowHandle -ne $picker.Edit.ToInt64()", field)
        self.assertIn("$info.AutomationId -cne '1152'", field)
        self.assertIn("$info.IsKeyboardFocusable -or ($info.Name -and ($phase -cne 'post'", field)
        self.assertIn("![string]::Equals($info.Name,$album)", field)
        self.assertIn("Compare($entry, $element::FromHandle($picker.Edit))", field)
        self.assertIn("return $value.Current.Value -ceq $album", locked)
        self.assertIn("return $entry.Current.ControlType -eq $types::Pane -and $picker.Matches($album)", locked)
        api = probe.PICKER_API
        self.assertNotIn("SendMessageTimeoutW(edit, 0x000C", api)
        self.assertIn("Active(main, pid) && IsWindowEnabled(main) && !IsWindow(popup)", api)
        self.assertIn("GetLastActivePopup(main) == main", api)
        self.assertIn("&& flag != IntPtr.Zero", api)
        self.assertIn("return Modified() && Matches(path)", api)
        self.assertIn("size.ToInt64() == path.Length && Focused()", api)
        self.assertIn("SendMessageTimeoutW(edit, 0x000E, IntPtr.Zero, IntPtr.Zero", api)
        for directed in ("popup, 0x0028, edit, (IntPtr)1", "edit, 0x00B1, IntPtr.Zero, (IntPtr)(-1)",
                         "edit, 0x00C2, IntPtr.Zero", "edit, 0x00B8, IntPtr.Zero, IntPtr.Zero",
                         "button, 0x00F5, IntPtr.Zero, IntPtr.Zero"):
            self.assertEqual(api.count("SendMessageTimeoutW(" + directed), 1)
        self.assertIn('Check() == "ok" && Focused() && EqualsText(edit, path)', api)
        self.assertIn('Matches(path) && Check() == "ok" && Focused()', api)
        self.assertLess(api.index('if (!Live()) return "modal"'), api.index("EnumChildWindows(popup"))
        self.assertEqual(api.count("EnumChildWindows(popup"), 1)

    def test_proxy_diagnostics_never_interpolate_a_name_handle_or_path(self):
        field = probe.PICKER.partition("function Read-FolderField($phase) {")[2].partition("function Add-Album")[0]
        stages = [line.strip() for line in field.splitlines() if "$script:stage" in line]
        self.assertGreaterEqual(len(stages), 8)
        for line in stages:
            self.assertRegex(line, r'^\$script:stage = "folder-\$phase-[a-z]+"$')
        self.assertEqual(re.findall(r"Read-FolderField '([^']+)'", probe.PICKER), ["pre", "post"])

    def test_generated_helpers_confirm_once_and_only_read_the_album_after_modal_destruction(self):
        for stage in STAGES:
            with self.subTest(stage=stage):
                source = probe.helper(stage)
                active = int(stage != "reopen")
                self.assertEqual(source.count("function Add-Album {"), active)
                self.assertEqual(len(re.findall(r"(?m)^ *Add-Album$", source)), active)
                for call in ("$picker.Focus()", "$picker.Write($album)", "$picker.Accept($album)",
                             "$picker.Closed()", "folder owned verified"):
                    self.assertEqual(source.count(call), active)
                if active:
                    call = source.index("$picker.Accept($album)")
                    closed = source.index("Wait-Iris 'folder-closed' { $picker.Closed() }", call)
                    verified = source.index("Assert-IrisOwner $window", closed)
                    self.assertLess(verified, source.index("Read-Album 0", call))
                    self.assertNotIn("Send-IrisKey", source[call:verified])

    def test_inspection_maps_ordinal_roles_without_editing_or_accepting_the_picker(self):
        scene = probe.helper("inspect")
        self.assertLess(len(subprocess.list2cmdline(["powershell", "-Command", scene]).encode("utf-16-le")), 64500)
        self.assertIn("$picker.Same($prior.controls)", scene)
        self.assertIn("$picker.Focus()", scene)
        self.assertIn("$picker.Focused()", scene)
        self.assertIn("$dialog.FindAll($scope, $focused)", scene)
        self.assertIn("$same::Compare($prior.direct, $direct)", scene)
        self.assertIn("$v.ProcessId -ne $player.Id", scene)
        for word in ("$picker.Write", "$picker.Accept", "0x00C2", "0x00F5", "0x00B1", "$player.CloseMainWindow",
                     "RootElement", "FocusedElement", "GetText(", ".Current.Value -ceq $album"):
            self.assertNotIn(word, scene)
        prefix = "".join(report("create").splitlines(keepends=True)[:7])
        # Windows may expose the name box as a Pane. The only focusable
        # Edit here is a separate address/search field without actual focus.
        observed = "map 33/110/1101/00 33/110/1101/00 1 12 0 000-04/042/1110/21"
        self.assertEqual(probe.picker_summary(42, prefix + observed),
                         "Focus=33/110/1101/00 native=33/110/1101/00 same=1 edits=12 children=0 "
                         "focusable=1 000-04/042/1110/21")
        line = "map 30/110/1111/01 30/110/1111/01 1 12 1 100-04/000/1110/20"
        result = probe.picker_summary(42, prefix + line + "\n")
        self.assertEqual(result, "Focus=30/110/1111/01 native=30/110/1111/01 same=1 edits=12 children=1 "
                                 "focusable=1 100-04/000/1110/20")
        for wrong in (line + " private", line + "\nextra", line.replace("12", "65"), line.replace("30/", "41/"),
                      line.replace(" 1 12 ", " 1 0 "), line.replace("1111", "1121"), line.replace("/01", "/99"),
                      line.replace("04/", "A.png/"), line + " 000-04/000/1110/20" * 8):
            with self.assertRaises(RuntimeError):
                probe.picker_summary(42, prefix + wrong)
        with self.assertRaises(RuntimeError):
            probe.picker_summary(43, prefix + line)
        with self.assertRaises(RuntimeError):
            probe.validate(42, "create", prefix + line)

    def test_picker_failure_codes_are_bounded_and_survive_the_sanitizing_watchdog(self):
        codes = set(re.findall(r'return "([^"]+)"', probe.PICKER_API))
        self.assertEqual(codes, {"modal", "ambiguous", "button", "field", "readonly", "replaced", "label",
                                 "changed", "ok"})
        with patch.object(subprocess, "CREATE_NO_WINDOW", 0, create=True), patch.object(subprocess, "run") as run:
            for code in codes - {"ok"}:
                detail = f"UIA folder-picker-{code} line 311 RuntimeException"
                run.return_value = subprocess.CompletedProcess([], 1, "must not leak", detail + "\r\n")
                with self.subTest(code=code), self.assertRaises(RuntimeError) as exc:
                    probe.profile._command([], ".", {}, 1)
                self.assertEqual(str(exc.exception), detail)
            for private in (r"C:\Users\private\album", "window title", "1\nextra", "失联"):
                run.return_value = subprocess.CompletedProcess([], 1, "", f"UIA folder-{private} line 1 Exception")
                with self.assertRaises(RuntimeError) as exc:
                    probe.profile._command([], ".", {}, 1)
                self.assertEqual(str(exc.exception), "profile helper failed (exit 1)")

    def test_only_confirmed_retirement_in_read_only_polling_discards_a_sample(self):
        for stage in STAGES:
            source = probe.helper(stage)
            trace = source.partition("function Wait-Rows(")[2].partition("function Read-Album(")[0]
            self.assertEqual(source.count("$readingRows = $true"), 1)
            self.assertIn("$readingRows = $true", trace)
            self.assertIn("$node.GetCurrentPropertyValue($element::ProcessIdProperty, $true)", source)
            self.assertIn("if ($who -isnot [int]) { 5 } elseif ($who -le 0) { 6 } elseif ($who -ne $player.Id) { 7 }", source)
            self.assertEqual(trace.count("catch [System.Windows.Automation.ElementNotAvailableException]"), 1)
            cursor = 0
            for step in ("$prev = $script:prior", "$script:prior = $null", "$result = & $reader",
                         "catch [System.Windows.Automation.ElementNotAvailableException]", "$script:retired += 1",
                         "Assert-IrisOwner $window", "if ($script:expired)", "throw", "Assert-IrisOwner $picks[0]",
                         "Assert-IrisOwner $row", "Assert-IrisOwner $script:focused"):
                cursor = trace.index(step, cursor) + len(step)
            self.assertNotIn("$player", trace.partition("function Read-Rows(")[0])
            for unsafe in ("SetFocus", "Invoke(", "Click", "Send", "Start-Sleep", "ScrollIntoView",
                           "Scroll(", "SetScrollPercent", "Select(", "NativeWindowHandle", "$env:"):
                self.assertNotIn(unsafe, trace)
            self.assertNotIn("IRIS_UIA_RECORDS", source)

    def test_each_scene_waits_for_real_controls_and_stable_ids_without_selecting_anything(self):
        for stage, reads in zip(STAGES, (22, 8, 16), strict=True):
            source = probe.helper(stage)
            trace = source.partition("function Wait-Rows(")[2].partition("function Read-Album(")[0]
            self.assertEqual(sum(line.startswith("rows ") for line in probe.expected(stage, RECORDS)), reads)
            for required in ("library-refresh", "elseif ($labels.Count) { 'playlist-open' } else { 'playlist-new' }",
                             "elseif ($title -ceq '列表项目') { 'playlist-play' }", "$result = & $reader",
                             "$same::Compare($prev.action,$ready)", "$same::Compare($prev.row,$script:focused)",
                             "$same::Compare($prev.page,$page)", "if ($gallery) { return $result }",
                             "$identity -cne ('playlist-item-' + $i)", "$name -cne $labels[$i]",
                             "$name -ceq ($labels[$i] + ' · ' + $path)", "$identity -cnotmatch '^library-item-",
                             "if ($script:sources -and $script:sources -cne ($ids -join '|'))"):
                self.assertIn(required, trace)

    def test_owner_diagnostics_precede_rows_and_propagate_any_non_timeout(self):
        for stage in STAGES:
            source = probe.helper(stage)
            self.assertIn("return Wait-Iris ('rows-' + $script:visit)", source)
            self.assertIn("$script:expired = $true; throw 'timed out'", source)
            self.assertIn("if ($script:expired) { $script:stage = 'rows-{0}-{1}-{2}'", source)
            self.assertIn("Assert-IrisOwner $nodes[0] $MyInvocation.ScriptLineNumber", source)
            for evidence in ("$player.HasExited", "$player.MainWindowHandle -ne $handle",
                             "$window.Current.ProcessId -ne $player.Id", "elseif (!$node) { 4 }",
                             "$MyInvocation.ScriptLineNumber,$bad", "throw 'wrong owner'"):
                self.assertIn(evidence, source)
            self.assertNotIn("$_.Exception.Message", source)
            self.assertLess(source.index("throw 'wrong owner'"), source.index("function Find-IrisNode"))

    def test_driver_reuses_foreground_checks_and_one_shot_stale_assertions(self):
        for stage in STAGES:
            source = probe.helper(stage)
            argv = [r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe", "-NoLogo", "-NoProfile",
                    "-NonInteractive", "-Mta", "-Command", source]
            self.assertLess(len(subprocess.list2cmdline(argv).encode("utf-16-le")), 62000)
            for needed in (
                "Assert-IrisOwner $node", "$player.MainWindowHandle -ne $handle",
                "![IrisProbe.Window]::Active($handle, $player.Id)", "if ($player.HasExited)",
                "$node.Current.ProcessId -ne $player.Id", "$row.GetCurrentPattern($choice).Current",
                "$list.GetCurrentPattern($selection).Current.GetSelection()", "Compare($selected.SelectionContainer, $list)",
                "Compare($button, $pause)", "$now.Value -ne $position", "$player.CloseMainWindow()",
                "throw 'node still available'", "throw 'retired action accepted'",
            ):
                self.assertIn(needed, source)
            for unsafe in ("SendKeys", "SendInput", "RootElement", "SetForegroundWindow", "GetDesktopWindow",
                           "Set-Clipboard", "--dev-profile", "--probe-profile", "Invoke-Expression", "ExecutionPolicy"):
                self.assertNotIn(unsafe, source)
            self.assertEqual("function Add-Album" in source, stage != "reopen")
            self.assertEqual("Test-IrisText $field '双图'" in source, stage == "create")
        self.assertIn("Test-IrisRetired 'slot' { $oldSlot.Select() }", probe.CREATE)
        self.assertIn("Test-IrisRetired 'confirm' { $oldConfirm.Invoke() }", probe.REOPEN)
        self.assertIn("Get-IrisFocus 'library-cancel' '取消并返回资料库' $false", probe.OBSERVE)
        self.assertNotIn("library-confirm-offline' '确认", probe.CREATE)
        self.assertIn("Get-IrisFocus 'library-confirm-offline' '确认", probe.REOPEN)
        self.assertIn("Test-IrisStatus 'input-status' '2/3  已选媒体  A.png'", probe.RECOVER)
        with patch.object(probe.profile, "helper", return_value="unknown shared launcher"):
            with self.assertRaises(RuntimeError):
                probe.helper("create")


class LibraryProcess(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.binary = self.root / "iris.exe"
        self.env = probe.restart.environment("windows", self.root, {"SYSTEMROOT": "Win", "IRIS_TOKEN": "foreign"})
        self.trial = probe.Trial(self.binary, self.root, self.env)
        self.parent = self.root / "普通资料"
        self.marker = self.parent / "iris-next" / "profile.id"
        self.calls = []

        def run(*args, rejected=False):
            self.calls.append((args, rejected))
            if rejected:
                self.assertEqual(args, ("--probe-video",))
                return b"usage: iris "
            self.assertEqual(args[:2], ("--profile-dir", self.parent))
            if args[2:] == ("--init-profile",):
                self.marker.parent.mkdir()
                self.marker.write_bytes(b"new marker")
                return b"iris-next: profile initialized\n"
            self.assertEqual(args[2:], ("--verify-profile",))
            return b"iris-next: profile verified\n"

        self.enterContext(patch.object(self.trial, "run", side_effect=run))
        self.init = self.enterContext(patch.object(probe.restart, "check_initialized"))
        self.windows = [MagicMock(pid=pid) for pid in (101, 102, 103)]
        for window in self.windows:
            window.wait.return_value = 0
            window.poll.side_effect = [None, 0]
        self.launch = self.enterContext(patch.object(subprocess, "Popen", side_effect=self.windows))
        self.shell = self.enterContext(patch.object(probe.profile, "_command",
                                                    side_effect=[report(s, i) for i, s in enumerate(STAGES, 101)]))

    def test_fresh_ordinary_profile_three_windows_and_identity_checks(self):
        self.trial.exercise()
        self.init.assert_called_once_with(self.marker.parent)
        self.assertEqual(self.launch.call_count, 3)
        self.assertEqual(self.shell.call_count, 3)
        self.assertEqual([call[0][-1] for call in self.calls],
                         ["--probe-video", "--init-profile", "--verify-profile", "--verify-profile", "--verify-profile"])
        for i, stage in enumerate(STAGES):
            launch = self.launch.call_args_list[i]
            self.assertEqual(launch.args[0], [self.binary, "--profile-dir", self.parent,
                                              "--", self.root / "media/anchor.y4m"])
            self.assertEqual(launch.kwargs["cwd"], self.root)
            self.assertEqual(launch.kwargs["env"]["USERPROFILE"], str(self.root))
            self.assertNotIn("IRIS_TOKEN", launch.kwargs["env"])
            self.assertEqual(launch.kwargs["stdin"], subprocess.DEVNULL)
            command, cwd, env, watchdog = self.shell.call_args_list[i].args
            self.assertEqual(command[-2:], ["-Command", probe.helper(stage)])
            self.assertNotIn("-ExecutionPolicy", command)
            self.assertEqual(env["IRIS_UIA_PID"], str(101 + i))
            self.assertNotIn("IRIS_UIA_RECORDS", env)
            self.assertEqual(cwd, self.root)
            self.assertEqual(watchdog, 90)
            self.windows[i].wait.assert_called_once_with(timeout=8)
            self.windows[i].kill.assert_not_called()

    def test_inspection_reaps_only_the_disposable_owner_without_continuing_the_scene(self):
        prefix = "".join(report("create", 101).splitlines(keepends=True)[:7])
        self.shell.side_effect = [prefix + "map 30/110/1111/01 30/110/1111/01 1 12 0\n"]
        self.windows[0].poll.side_effect = [None, None]
        with self.assertRaisesRegex(probe._Inspected, "Focus=30/110"):
            self.trial.exercise(inspect_picker=True)
        self.assertEqual(self.launch.call_count, 1)
        self.assertEqual(self.shell.call_count, 1)
        self.assertEqual(self.shell.call_args.args[0][-1], probe.helper("inspect"))
        self.windows[0].kill.assert_called_once()
        self.windows[0].wait.assert_called_once_with(timeout=5)

    def test_picker_rejection_reaps_only_its_process_and_never_retries_a_confirmation(self):
        self.shell.side_effect = [RuntimeError("UIA folder-invoke-replaced line 293 RuntimeException")]
        self.windows[0].poll.side_effect = [None, None]
        with self.assertRaisesRegex(RuntimeError, "create UIA failed .*folder-invoke-replaced"):
            self.trial.exercise()
        self.assertEqual(self.launch.call_count, 1)
        self.assertEqual(self.shell.call_count, 1)
        self.windows[0].kill.assert_called_once()
        self.windows[0].wait.assert_called_once_with(timeout=5)
        self.windows[1].kill.assert_not_called()

    def test_helper_failure_reaps_only_current_process_and_never_replays_input(self):
        self.shell.side_effect = [report("create", 101), RuntimeError("UIA foreground line 9 Exception")]
        self.windows[1].poll.side_effect = [None, None]
        with self.assertRaisesRegex(RuntimeError, "reopen UIA failed"):
            self.trial.exercise()
        self.assertEqual(self.launch.call_count, 2)
        self.windows[0].kill.assert_not_called()
        self.windows[1].kill.assert_called_once()
        self.windows[1].wait.assert_called_once_with(timeout=5)
        self.windows[2].kill.assert_not_called()

    def test_reject_changes_even_if_the_uia_report_is_complete(self):
        def replace_marker(*_):
            self.marker.write_bytes(b"different profile")
            return report("create", 101)

        self.shell.side_effect = replace_marker
        with self.assertRaisesRegex(RuntimeError, "unexpected change"):
            self.trial.exercise()
        self.assertEqual(self.launch.call_count, 1)

    def test_unselected_sibling_must_remain_unchanged(self):
        def edit_image(*_):
            (self.root / "media/other/A.png").write_bytes(b"overwritten")
            return report("create", 101)

        self.shell.side_effect = edit_image
        with self.assertRaisesRegex(RuntimeError, "unexpected change"):
            self.trial.exercise()
        self.assertEqual(self.launch.call_count, 1)

    def test_exit_before_uia_never_hands_a_dead_pid_to_the_shell(self):
        self.windows[0].poll.side_effect = [1, 1]
        with self.assertRaisesRegex(RuntimeError, "exited before UIA"):
            self.trial.exercise()
        self.shell.assert_not_called()
        self.windows[0].kill.assert_not_called()

    def test_no_devtools_fallback(self):
        with patch.object(self.trial, "run", return_value=b"missing video"):
            with self.assertRaisesRegex(RuntimeError, "ordinary build"):
                self.trial.exercise()
        self.launch.assert_not_called()
        self.assertFalse(self.parent.exists())


if __name__ == "__main__":
    unittest.main()
