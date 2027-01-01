"""Offline counterexamples for the synthetic Windows gallery UIA scenario."""
from pathlib import Path
import re
import struct
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch
import zlib

if __package__:
    from . import probe_gallery_uia as probe
else:
    import probe_gallery_uia as probe


def transcript(pid=42):
    return "".join(f"{pid} {row}\n" for row in probe.expected())


class GalleryUIATests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()

    def test_explicit_inputs_keep_two_occurrences_and_a_distinct_end_of_list(self):
        args = probe.make_album(self.root)
        self.assertEqual(len(args), 398)
        self.assertEqual(len(set(args)), 397)
        self.assertEqual(args[1], args[3])
        self.assertEqual([p.name for p in args[:4]], ["clip.y4m", "a.png", "b.png", "a.png"])
        self.assertEqual([p.name for p in args[-2:]], ["p397.png", "p398.png"])
        self.assertEqual(set(self.root.iterdir()), {self.root / "album"})
        self.assertEqual(set((self.root / "album").iterdir()), {self.root / arg for arg in args})
        self.assertTrue((self.root / args[0]).read_bytes().startswith(b"YUV4MPEG2 W96 H64"))
        for index, path in enumerate(args[1:], 2):
            self.assertEqual(path.parent, Path("album"))
            data = (self.root / path).read_bytes()
            self.assertEqual(data[:8], b"\x89PNG\r\n\x1a\n")
            width, height = struct.unpack(">II", data[16:24])
            self.assertEqual((width, height), (480, 2400) if index <= 4 else (32, 24))
            payload = data.index(b"IDAT") + 4
            size = struct.unpack(">I", data[payload - 8:payload - 4])[0]
            pixels = zlib.decompress(data[payload:payload + size])
            self.assertEqual(len(pixels), height * (1 + width * 3))
        self.assertNotEqual((self.root / args[1]).read_bytes(), (self.root / args[2]).read_bytes())
        self.assertNotEqual((self.root / args[-2]).read_bytes(), (self.root / args[-1]).read_bytes())

    def test_ordered_evidence_and_ownership_are_required_for_every_step(self):
        body = transcript()
        probe.validate(42, body)
        rows = body.splitlines()
        for i, row in enumerate(rows):
            for changed in ([], [row, row], ["44" + row[2:]]):
                with self.subTest(line=i), self.assertRaises(RuntimeError):
                    probe.validate(42, "\n".join(rows[:i] + changed + rows[i + 1:]))
        for before, after in (
            ("selected=True focus=True", "selected=False focus=True"),
            ("gallery-option-398", "gallery-option-397"),
            ("ControlType.ListItem", "ControlType.Button"),
            ("缩略图不可用", "缩略图加载中"),
            ("缩略图已就绪", "缩略图加载中"),
            ("397/398  打开失败", "397/398  已选媒体"),
            ("4/398  已选媒体  a.png", "2/398  已选媒体  a.png"),
            ("tools-width", "volume"),
            ("choices gallery-all", "choices gallery-media"),
            ("gallery-photos ControlType", "gallery-all ControlType"),
            ("photo-filmstrip", "gallery-list"),
            ("缩放比例 119%", "缩放比例 100%"),
            ("retired zoom rejected", "retired zoom accepted"),
            ("retired width rejected", "retired width accepted"),
            ("retired retry rejected", "retired retry accepted"),
            ("retired attempt rejected", "retired attempt accepted"),
            ("feedback-field ControlType.Edit 反馈内容 empty=True", "feedback-field ControlType.Edit 反馈内容 empty=False"),
            ("retired failure-report rejected", "retired failure-report accepted"),
            ("input-play ControlType.Button 重试", "input-play ControlType.Button 播放"),
            ("retired option rejected", "retired option accepted"),
            ("nodes removed", "nodes retained"),
        ):
            with self.subTest(step=before):
                self.assertIn(before, body)
                with self.assertRaises(RuntimeError):
                    probe.validate(42, body.replace(before, after, 1))

    def test_reentries_and_real_key_traversal_have_observable_checkpoints(self):
        scenario = probe.GALLERY
        moves = re.findall(r"(?m)^    Move-GalleryFixture (\d+) \$(true|false)$", scenario)
        self.assertEqual(moves, [
            ("398", "false"), ("397", "false"), ("398", "true"),
            ("398", "false"), ("398", "true"), ("397", "true"),
            ("398", "false"), ("398", "true"),
        ])
        self.assertIn("$retry = Get-IrisTab 'gallery-preview-retry' '重试缩略图'", scenario)
        self.assertIn("GetCurrentPattern($selection).Current.GetSelection()", scenario)
        self.assertIn("Current.SelectionContainer", scenario)
        self.assertIn("Current.BoundingRectangle", scenario)
        self.assertNotIn("Start-Sleep", scenario)
        retired = re.findall(r"(?m)^    Test-IrisRetired '([^']+)'", scenario)
        self.assertEqual(retired, [
            "projection", "option", "retry", "reselection", "restored", "attempt", "failure-report",
            "reappeared", "sidebar", "width", "zoom", "occurrence", "strip-retry",
            "strip-end", "strip",
        ])
        rows = probe.expected()
        self.assertEqual([r for r in rows if r.startswith("retired ")],
                         [f"retired {step} rejected" for step in retired])
        target = "gallery-option-398 ControlType.ListItem 图片，p398.png，缩略图"
        self.assertEqual([row[len(target):].split(" selected=")[0] for row in rows if row.startswith(target)], [
            "不可用 gallery-list", "已就绪 gallery-list", "不可用 gallery-list", "已就绪 gallery-list",
            "不可用 photo-filmstrip", "已就绪 photo-filmstrip", "已就绪 gallery-list",
        ])

    def test_missing_media_opens_a_blank_report_and_returns_focus_before_retry(self):
        steps = probe.GALLERY.partition("Test-IrisStatus 'media-status'")[2]
        for action in [
            "Get-IrisFocus 'media-feedback' '离线反馈' $true",
            "Send-IrisKey 13",
            "Get-IrisDialog",
            "Find-IrisNode 'feedback-field' $page",
            "$field.Current.HasKeyboardFocus",
            "$value.Value -cne ''",
            "Find-IrisNode 'feedback-selected-details' $page",
            "Find-IrisNode 'feedback-remove' $page",
            "Find-IrisNode 'feedback-detach-errors' $page",
            "Send-IrisKey 27",
            "Get-IrisFocus 'media-feedback' '离线反馈' $false",
            "$oldReport = $report.GetCurrentPattern($invoke)",
            "Move-GalleryFixture 397 $true",
            "Test-GalleryPhoto '397/398",
            "Test-IrisRetired 'failure-report'",
        ]:
            before, found, steps = steps.partition(action)
            self.assertTrue(found, action)
            self.assertNotRegex(before, r"Invoke-IrisButton|Test-IrisText|feedback-(pick|copy|export)")

    def test_actions_stay_on_the_owned_tree_and_generated_files(self):
        script = probe.helper()
        self.assertIn("Assert-IrisOwner $window", script)
        self.assertIn("::Active($handle, $player.Id)", script)
        self.assertIn("::PostKey($handle, $player.Id, $key)", script)
        self.assertIn("SelectionItemPattern", script)
        self.assertIn("ExpandCollapsePattern", script)
        self.assertIn("TogglePattern", script)
        self.assertIn("Test-IrisRetired 'option'", script)
        self.assertIn("[IO.File]::Move(", script)
        self.assertIn("ReparsePoint", script)
        self.assertIn("397, 398", script)
        self.assertIn("Move-GalleryFixture 397 $false", script)
        self.assertIn("Move-GalleryFixture 397 $true", script)
        self.assertIn("Move-GalleryFixture 398 $false", script)
        self.assertIn("Move-GalleryFixture 398 $true", script)
        self.assertIn("Send-ListKey 82", script)
        self.assertIn("Send-ListKey 117", script)
        self.assertIn("$disclosure.Expand()", script)
        self.assertIn("$disclosure.Collapse()", script)
        self.assertNotRegex(script, r"(?i)RootElement|FocusedElement|GetDesktopWindow|SetForegroundWindow|"
                                    r"AttachThreadInput|SendInput|SendKeys|keybd_event|CopyFromScreen|"
                                    r"RecycleBin|Clipboard|Remove-Item|\.Delete\(|::Delete\(|Start-Process|"
                                    r"gallery-add|OpenFileDialog|SaveFileDialog|photo-delete|photo-copy")
        self.assertNotIn("Test-IrisRange 'volume' 37", script)
        self.assertNotIn("Test-IrisRange 'position' 8", script)
        with patch.object(probe.profile, "PROFILE", ""):
            with self.assertRaises(RuntimeError):
                probe.helper()

    def exercise(self, fault=None):
        binary = self.root / "iris.exe"
        binary.touch()
        self.player = MagicMock(pid=385)
        self.player.poll.return_value = None if fault in ("timeout", "foreground", "hang") else 0
        self.player.wait.return_value = 1 if fault == "unclean" else 0
        if fault == "hang":
            self.player.wait.side_effect = [subprocess.TimeoutExpired("Iris", 3), 0]

        def check(kwargs):
            self.temp = root = kwargs["cwd"]
            env = kwargs["env"]
            for name in ("TEMP", "TMP", "TMPDIR", "HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA"):
                self.assertEqual(Path(env[name]), root)
            self.assertNotIn("IRIS_SETTINGS", env)
            self.assertEqual(kwargs["stdin"], subprocess.DEVNULL)
            return root

        def spawn(command, **kwargs):
            root = check(kwargs)
            self.assertEqual(command[:2], [binary, "--"])
            self.assertEqual(len(command[2:]), 398)
            self.assertTrue(all((root / p).is_file() and p.parent == Path("album") for p in command[2:]))
            self.assertFalse(any(k.startswith("IRIS_") for k in kwargs["env"]))
            self.assertLess(len(subprocess.list2cmdline(command).encode("utf-16-le")) // 2, 32767)
            return self.player

        def run(command, **kwargs):
            root = check(kwargs)
            self.assertEqual(command[0], self.root / "System32/WindowsPowerShell/v1.0/powershell.exe")
            self.assertEqual(command[1:-1], ["-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command"])
            self.assertEqual(command[-1], probe.helper())
            self.assertEqual(kwargs["env"]["IRIS_UIA_PID"], "385")
            self.assertEqual(kwargs["env"]["IRIS_UIA_M2"], "1")
            self.assertIn(kwargs["timeout"], range(1, 121))
            self.assertLess(len(subprocess.list2cmdline(command).encode("utf-16-le")) // 2, 32767)
            if fault == "timeout":
                raise subprocess.TimeoutExpired(command, kwargs["timeout"])
            if fault == "foreground":
                return subprocess.CompletedProcess(command, 1, stdout="sensitive-sample", stderr="sensitive-sample")
            # Replay every move in order, including removal of a cached file.
            for slot, restore in re.findall(r"(?m)^    Move-GalleryFixture (\d+) \$(true|false)$", command[-1]):
                file = root / "album" / f"p{slot}.png"
                held = file.with_suffix(".png.held")
                source, target = (held, file) if restore == "true" else (file, held)
                self.assertFalse(target.exists())
                source.rename(target)
            if fault == "lost":
                (root / "album/p397.png").rename(root / "album/gone.png")
            if fault == "changed":
                (root / "album/a.png").write_bytes(b"changed")
            if fault == "leaked":
                (root / "iris-next-dev-sample").mkdir()
            return subprocess.CompletedProcess(command, 0, stdout=transcript(999 if fault == "wrong" else 385),
                                                stderr="")

        env = {"SYSTEMROOT": str(self.root), "IRIS_SETTINGS": "private", "IRIS_UIA_PID": "999"}
        with patch.dict(probe.os.environ, env), patch.object(probe.sys, "platform", "win32"), \
             patch.object(subprocess, "CREATE_NO_WINDOW", 0x08000000, create=True), \
             patch.object(subprocess, "Popen", side_effect=spawn), patch.object(subprocess, "run", side_effect=run), \
             patch("builtins.print"):
            probe.run(binary)

    def test_only_the_explicit_temporary_batch_reaches_the_player(self):
        self.exercise()
        self.assertFalse(self.temp.exists())
        self.player.wait.assert_called()
        self.player.kill.assert_not_called()

    def test_windows_failures_clean_up_without_printing_raw_reports(self):
        for fault in ("timeout", "foreground", "hang", "unclean", "wrong", "lost", "changed", "leaked"):
            with self.subTest(fault=fault), self.assertRaises(RuntimeError) as caught:
                self.exercise(fault)
            self.assertNotIn("sensitive-sample", str(caught.exception))
            self.assertFalse(self.temp.exists())
            if fault in ("timeout", "foreground", "hang"):
                self.player.kill.assert_called_once_with()
                self.player.wait.assert_called()

    def test_non_windows_fails_before_generating_media(self):
        with patch.object(probe.sys, "platform", "darwin"), patch.object(probe, "make_album") as create:
            with self.assertRaisesRegex(RuntimeError, "Windows"):
                probe.run(Path("not-real"))
            create.assert_not_called()


if __name__ == "__main__":
    unittest.main()
