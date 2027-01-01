"""Offline safety and evidence checks for Windows local feedback."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch

if __package__:
    from . import probe_feedback_uia as probe
else:
    import probe_feedback_uia as probe


def transcript(stage, pid=42):
    return "".join(f"{pid} {row}\n" for row in probe.expected(stage))


class FeedbackUIATests(unittest.TestCase):
    def test_guide_and_offline_help_require_visible_content_without_using_the_urls(self):
        code = probe.helper("change")
        for part in ("拖入文件或文件夹", "时间跳转", "本机预览和导出", "Shift+Tab",
                     "无需登录", "不自动补交", "iris-feedback.txt", "iris-feedback.zip",
                     "https://github.com/Alpenl/iris/issues", "https://github.com/Alpenl/iris/releases",
                     "https://github.com/Alpenl/iris/security/advisories/new", "https://github.com/iris-plugins"):
            with self.subTest(part=part):
                self.assertIn(part, code)
        self.assertNotRegex(code, r"(?i)Invoke-WebRequest|Start-Process|WebClient|ShellExecute")
        for stage in ("change", "private", "delete"):
            output = transcript(stage)
            self.assertEqual(output.count("42 guide local navigation\n"), output.count("42 palette-feedback "))
            self.assertEqual(output.count("42 note feedback-local\n"), output.count("42 feedback-field "))
            self.assertNotIn("https://", output)
        self.assertIn("42 help offline channels\n", transcript("change"))
        self.assertIn("42 note feedback-link-note\n", transcript("change"))
        self.assertIn("42 note feedback-save-note\n", transcript("change"))
        self.assertNotIn("42 note feedback-save-note\n", transcript("private"))
        self.assertIn("42 note feedback-services-note\n", transcript("private"))

    def test_help_actions_are_reachable_by_tab_without_copying(self):
        code = probe.helper("change").partition("Invoke-Feedback 'feedback-help'")[2]
        output = transcript("change").partition("42 help offline channels\n")[2]
        for action, label in (("back", "返回"), ("source", "复制源码网址"), ("releases", "复制发行说明网址"),
                              ("plugin-source", "复制插件组织网址"), ("security", "复制私密安全报告网址")):
            step = f"Get-IrisTab 'feedback-{action}' '{label}'"
            before, found, code = code.partition(step)
            self.assertTrue(found, step)
            self.assertNotIn("Invoke-Feedback", before)
            self.assertNotIn("Get-IrisFocus", before)
            line = f"42 feedback-{action} ControlType.Button {label} focus=True\n"
            self.assertTrue(output.startswith(line), line)
            output = output[len(line):]
        self.assertTrue(code.lstrip().startswith("Send-IrisKey 27"))

    def test_existing_draft_is_read_before_replace_and_back_retains_unsaved_text(self):
        code = probe.helper("change").partition("peer activated")[2]
        steps = [
            "Test-IrisText $field '未保存的临时文字'",
            "Test-FeedbackReview '未保存的临时文字' 'edit copy draft export'",
            "Get-IrisTab 'feedback-edit' '返回修改'",
            "Get-IrisTab 'feedback-copy' '复制文字'",
            "Get-FeedbackDraft '合成反馈乙' $true",
            "Send-IrisKey 27",
            "Get-FeedbackPage '反馈预览' 'edit copy replace export' '导出文字' '未保存的临时文字'",
            "Send-IrisKey 27",
            "Get-FeedbackEdit '未保存的临时文字' $true",
            "Get-FeedbackDraft '合成反馈乙'",
            "Test-IrisRetired 'prior-restore'",
            "Invoke-Feedback 'feedback-restore'",
        ]
        for step in steps:
            before, found, code = code.partition(step)
            self.assertTrue(found, step)
            self.assertNotIn("Invoke-Feedback 'feedback-copy'", before)
        output = transcript("change")
        unseen = "42 choices edit copy draft export\n"
        self.assertEqual(output.count(unseen), 1)
        self.assertIn("42 note feedback-revision\n", output)
        self.assertLess(output.index(unseen), output.index("42 retired prior-restore rejected"))
        for wrong in ("save", "replace", "delete"):
            with self.subTest(wrong=wrong), self.assertRaises(RuntimeError):
                probe.validate(42, "change", output.replace(unseen, unseen.replace("draft", wrong)))

    def test_email_and_version_are_reviewed_removed_and_never_logged(self):
        code = probe.helper("delete").partition("Test-IrisRetired 'delete'")[2]
        for step in [
            "Test-Details '未添加' '未添加' 'enter-email environment'",
            "Invoke-Feedback 'feedback-environment'",
            "Test-Details '未添加' '已添加' 'enter-email remove-environment'",
            "Invoke-Feedback 'feedback-enter-email'",
            "Get-FeedbackPage '添加联系邮箱' 'back attach-email' '联系邮箱' ''",
            "Assert-IrisOwner $field",
            "$oldMail.SetValue($address)",
            "Invoke-Feedback 'feedback-attach-email'",
            "Test-Details $address '已添加' 'remove-email remove-environment'",
            "Test-IrisRetired 'email-field'",
            'Test-FeedbackReview "合成联系测试`n`n联系邮箱`n$address`n`n版本与平台`n$platform"',
            "Invoke-Feedback 'feedback-remove-email'",
            "Test-Details '未添加' '已添加' 'enter-email remove-environment'",
            "Invoke-Feedback 'feedback-remove-environment'",
            "Test-Details '未添加' '未添加' 'enter-email environment'",
            "Test-FeedbackReview '合成联系测试' 'edit copy save export'",
        ]:
            before, found, code = code.partition(step)
            self.assertTrue(found, step)
            self.assertNotRegex(before, r"Invoke-Feedback 'feedback-(save|copy|export|replace)'")
        output = transcript("delete")
        self.assertNotIn("@", output)
        self.assertNotIn("Test-IrisText $field $address", probe.helper("delete"))
        self.assertNotIn("feedback-email-field", transcript("private"))
        for change in ["retired email-field rejected", "choices back remove-email remove-environment",
                       "choices back enter-email remove-environment"]:
            self.assertIn(change, output)
            with self.assertRaises(RuntimeError):
                probe.validate(42, "delete", output.replace(change, "unverified", 1))

    def test_draft_delete_requires_tabbing_past_back_on_the_owned_dialog(self):
        code = probe.helper("delete")
        self.assertIn("Test-FeedbackReview '合成临时反馈' 'edit copy draft export'", code)
        self.assertIn("Get-FeedbackEdit '合成临时反馈' $true", code)
        self.assertLess(code.index("Get-IrisTab 'feedback-back' '返回'"),
                        code.index("Invoke-Feedback 'feedback-delete' '删除已存草稿' $true"))
        body = transcript("delete")
        self.assertLess(body.index("42 choices edit copy draft export\n"), body.index("42 note feedback-revision\n"))
        self.assertLess(body.index("42 note feedback-revision\n"), body.index("42 feedback-draft "))
        self.assertNotIn("replace", body)
        back = "42 feedback-back ControlType.Button 返回 focus=True\n"
        self.assertEqual(body.count(back), 1)
        with self.assertRaises(RuntimeError):
            probe.validate(42, "delete", body.replace(back, ""))

    def test_evidence_binds_each_step_to_its_stage_owner_and_order(self):
        for stage in ("change", "private", "delete"):
            body = transcript(stage)
            probe.validate(42, stage, body)
            rows = body.splitlines()
            for i, row in enumerate(rows):
                for replace in ([], [row, row], ["43" + row[2:]]):
                    with self.subTest(stage=stage, line=i), self.assertRaises(RuntimeError):
                        probe.validate(42, stage, "\n".join(rows[:i] + replace + rows[i + 1:]))
        for stage, old, new in (
            ("change", "feedback-preview ControlType.Button", "feedback-export ControlType.Button"),
            ("change", "background=hidden", "background=visible"),
            ("change", "feedback-body ControlType.Document", "feedback-body ControlType.Edit"),
            ("change", "focus=True", "focus=False"),
            ("change", "retired save rejected", "retired save accepted"),
            ("change", "retired first-field rejected", "retired first-field accepted"),
            ("change", "key released", "key applied"),
            ("change", "peer activated", "peer missing"),
            ("change", "limit rejected", "limit truncated"),
            ("private", "edit copy export", "edit copy save export"),
            ("private", "隐私窗口（实验）", "普通"),
            ("private", "ordinary text hidden", "ordinary text visible"),
            ("private", "cancel help pick", "cancel help draft pick"),
            ("delete", "已删除本机文字草稿。", "读取失败"),
        ):
            with self.subTest(stage=stage, old=old):
                output = transcript(stage)
                self.assertIn(old, output)
                with self.assertRaises(RuntimeError):
                    probe.validate(42, stage, output.replace(old, new, 1))
        with self.assertRaises(RuntimeError):
            probe.validate(42, "private", transcript("delete"))
        with self.assertRaises(RuntimeError):
            probe.helper("invalid")

    def test_local_controls_do_not_enable_a_service_or_expose_private_activity(self):
        code = probe.helper("delete")
        self.assertIn("GetCurrentPattern($toggle).Current.ToggleState", code)
        self.assertIn("IsKeyboardFocusable -or $node.Current.IsEnabled", code)
        self.assertNotRegex(code, r"\.Toggle\(|Invoke-Feedback 'feedback-(usage|automatic-errors)'")
        for marker in ("没有接收方", "服务端无留存", "player open 1", "不会补报"):
            self.assertIn(marker, code)
        self.assertNotIn("feedback-privacy ControlType.Button", transcript("private"))
        self.assertIn("note feedback-recording", transcript("private"))
        output = transcript("delete")
        for old, new in (
            ("privacy tab return", "wrong tab stop"),
            ("toggle=Off", "toggle=On"),
            ("disabled=True", "disabled=False"),
            ("自动错误摘要 disabled", "使用统计 disabled"),
            ("retired previous-pause rejected", "retired previous-pause accepted"),
            ("back resume-errors privacy", "back pause-errors privacy"),
        ):
            with self.subTest(old=old), self.assertRaises(RuntimeError):
                probe.validate(42, "delete", output.replace(old, new, 1))

    def test_no_picker_clipboard_desktop_or_foreign_window_action(self):
        for stage in ("change", "private", "delete"):
            code = probe.helper(stage)
            self.assertIn("Assert-IrisOwner $button", code)
            self.assertIn("[IrisProbe.Window]::Active($handle, $player.Id)", code)
            self.assertIn("Test-IrisText $field", code)
            self.assertNotRegex(code, r"(?i)RootElement|FocusedElement|SetForegroundWindow|SendKeys|SendInput|"
                                      r"AttachThreadInput|keybd_event|Clipboard|Start-Process|Start-Job|"
                                      r"CopyFromScreen|EnumWindows|FindWindow|GetDesktopWindow")
            self.assertNotRegex(code, r"Send-IrisKey 13\b|Invoke-IrisButton .*pick|Invoke-IrisButton .*export")
            allowed = code.partition("function Invoke-Feedback")[2].partition("function Get-FeedbackStatus")[0]
            self.assertIn("'feedback-preview'", allowed)
            self.assertNotRegex(allowed, r"feedback-(pick|export|copy|source|security|releases|plugin-source)")
            if stage == "private":
                self.assertIn("$node.Current.HelpText", code)
                self.assertIn("[System.Windows.Automation.ValuePattern]::ValueProperty", code)
                self.assertIn("if ($privateMode", allowed)
            if stage == "change":
                self.assertIn("Active(hwnd, pid) && PostMessageW", code)
                self.assertIn("GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern)", code)
            else:
                self.assertNotIn("FeedbackEdge(", code)
                self.assertNotIn("Invoke-Feedback 'palette-new_window'", code)
        with patch.object(probe.profile, "PROFILE", "invalid"):
            with self.assertRaises(RuntimeError):
                probe.helper("change")

    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.binary = root / "iris.exe"
        self.binary.touch()

    def exercise(self, fault=None):
        self.events, self.players = [], []
        fixture = None

        def owned(kwargs):
            env = kwargs["env"]
            self.root = root = kwargs["cwd"]
            self.assertEqual(kwargs["stdin"], subprocess.DEVNULL)
            for key in ("TEMP", "TMP", "TMPDIR", "APPDATA", "LOCALAPPDATA", "USERPROFILE", "HOME"):
                self.assertEqual(Path(env[key]), root)
            self.assertNotIn("IRIS_SETTINGS", env)
            return root

        def launch(command, **kwargs):
            root = owned(kwargs)
            phase = ("change", "private", "delete")[len(self.players)]
            self.events.append(phase)
            args = ["--private-window"] if phase == "private" else ["--dev-profile", fixture]
            self.assertEqual(command, [self.binary, *args, root / "media" / "clip.y4m"])
            self.assertFalse(any(k.startswith("IRIS_") for k in kwargs["env"]))
            self.assertTrue(command[-1].read_bytes().startswith(b"YUV4MPEG2 W96 H64 F10:1 "))
            player = MagicMock(pid=81 + len(self.players))
            player.wait.return_value = 0
            if fault == "stuck":
                player.wait.side_effect = [subprocess.TimeoutExpired(command, 3), 0]
            player.poll.return_value = None if fault in ("timeout", "stuck", "foreground") else 0
            self.players.append(player)
            return player

        def execute(command, **kwargs):
            nonlocal fixture
            root = owned(kwargs)
            self.assertIn(kwargs["timeout"], range(1, 100))
            if command[0] == self.binary:
                _, op, fixture, step = command
                self.assertEqual((op, step), ("--probe-profile", "init"))
                self.assertEqual(fixture.parent, root)
                self.assertRegex(fixture.name, r"^iris-next-restart-[a-f0-9]{32}$")
                self.assertFalse(fixture.exists())
                (fixture / "iris-next").mkdir(parents=True)
                self.events.append(step)
                record = dict(revision=0, layout=False, resume=True, progress=0, library=int(fault == "dirty"))
                return subprocess.CompletedProcess(command, 0, stdout=json.dumps(record), stderr="")
            env = kwargs["env"]
            phase = self.events[-1]
            self.assertEqual(command[0], self.binary.parent / "System32/WindowsPowerShell/v1.0/powershell.exe")
            self.assertEqual(command[1:-1], ["-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command"])
            self.assertLess(len(subprocess.list2cmdline(command).encode("utf-16-le")) // 2, 32767)
            self.assertEqual(command[-1], probe.helper(phase))
            player = self.players[-1]
            self.assertEqual(env["IRIS_UIA_PID"], str(player.pid))
            self.assertEqual(env["IRIS_UIA_M2"], "1")
            if fault == "timeout":
                raise subprocess.TimeoutExpired(command, kwargs["timeout"])
            if fault == "foreground":
                return subprocess.CompletedProcess(command, 1, stdout="", stderr="sensitive-sample")
            if fault == "leak":
                (root / "iris-next-dev-unclean").mkdir()
            draft = fixture / "iris-next" / "feedback-draft.json"
            if phase == "private":
                if fault == "private-write":
                    (fixture / "iris-next" / "side").write_bytes(b"private")
            else:
                record = dict(version=1, profile=82, generation=2 if phase == "change" else 3,
                              author="合成反馈丙" if phase == "change" else None)
                if fault == "bad-body":
                    record["author"] = "sensitive-sample"
                if fault == "double-write":
                    record["generation"] += 1
                if phase == "delete" and fault == "still-saved":
                    record["author"] = "合成反馈丙"
                if phase == "delete" and fault == "wrong-owner":
                    record["profile"] += 1
                draft.write_text(json.dumps(record), encoding="utf-8")
            pid = player.pid + int(fault == "wrong-pid")
            return subprocess.CompletedProcess(command, 0, stdout=transcript(phase, pid), stderr="")

        env = {"SYSTEMROOT": str(self.binary.parent), "IRIS_SETTINGS": "sensitive-sample", "IRIS_UIA_PID": "1"}
        with patch.dict(probe.os.environ, env), patch.object(probe.sys, "platform", "win32"), \
             patch.object(subprocess, "CREATE_NO_WINDOW", 0x08000000, create=True), \
             patch.object(subprocess, "Popen", side_effect=launch), patch.object(subprocess, "run", side_effect=execute), \
             patch("builtins.print"):
            probe.run(self.binary)

    def test_normal_peer_private_and_restart_are_isolated(self):
        self.exercise()
        self.assertEqual(self.events, ["init", "change", "private", "delete"])
        self.assertFalse(self.root.exists())
        for child in self.players:
            child.kill.assert_not_called()
            child.wait.assert_called()

    def test_failures_do_not_expose_the_draft_or_leave_a_process(self):
        for fault in ("dirty", "bad-body", "double-write", "still-saved", "wrong-owner", "private-write",
                      "wrong-pid", "timeout", "stuck", "foreground", "leak"):
            with self.subTest(fault=fault), self.assertRaises(RuntimeError) as caught:
                self.exercise(fault)
            self.assertNotIn("sensitive-sample", str(caught.exception))
            self.assertFalse(self.root.exists())
            if fault == "dirty":
                self.assertFalse(self.players)
            if fault in ("timeout", "stuck", "foreground"):
                self.assertEqual(len(self.players), 1)
                self.players[0].kill.assert_called_once_with()
                self.players[0].wait.assert_called()

    def test_draft_must_contain_only_the_explicitly_saved_text(self):
        root = self.binary.parent
        folder = root / "iris-next"
        folder.mkdir()
        draft = folder / "feedback-draft.json"
        record = dict(version=1, profile=82, generation=2, author="合成反馈丙")
        for change in ({"profile": True}, {"generation": 2.0}, {"version": 2},
                       {"author": "not reviewed"}, {"extra": "sensitive-sample"}):
            draft.write_text(json.dumps(record | change), encoding="utf-8")
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                probe.check_draft(root, 2, "合成反馈丙")
        for body in (" " * 24576 + json.dumps(record), "{", "[]"):
            draft.write_text(body, encoding="utf-8")
            with self.assertRaises(RuntimeError):
                probe.check_draft(root, 2, "合成反馈丙")

    def test_deletion_evidence_cannot_hide_extra_text_or_revision_fields(self):
        root = self.binary.parent
        folder = root / "iris-next"
        folder.mkdir()
        draft = folder / "feedback-draft.json"
        record = '{"version":1,"profile":82,"generation":3,"author":null}'
        for case, data in (
            ("retained", record.replace('"author"', '"author":"sensitive-sample","author"').encode()),
            ("revision", record.replace('"generation"', '"generation":2,"generation"').encode()),
            ("owner", record.replace("82", str(1 << 64)).encode()),
            ("encoding", record.encode("utf-16")),
            ("nested", b'[' * 2048 + b']' * 2048),
        ):
            draft.write_bytes(data)
            with self.subTest(case=case):
                with self.assertRaises(RuntimeError) as caught:
                    probe.check_draft(root, 3, None)
                self.assertNotIn("sensitive-sample", str(caught.exception))

    def test_non_windows_fails_before_reading_profiles(self):
        with patch.object(probe.sys, "platform", "linux"), patch.object(subprocess, "Popen") as launch:
            with self.assertRaisesRegex(RuntimeError, "Windows"):
                probe.run(Path("not-real"))
            launch.assert_not_called()


if __name__ == "__main__":
    unittest.main()
