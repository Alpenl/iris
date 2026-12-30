"""Independent failure cases for ordinary Windows library photos and note conflicts."""
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch

if __package__:
    from . import probe_photo_marks_uia as probe
else:
    import probe_photo_marks_uia as probe


def report(rows, pid=77):
    return "".join(f"{pid} {row}\n" for row in rows)


INDEX = """transport ControlType.Button 暂停 focus=True
transport ControlType.Button 播放 focus=True
position ControlType.Slider 播放进度 0/1.5/10
gallery ControlType.Button 图库侧栏 focus=True
rows gallery-list 图库项目 focus=0 ids=gallery-option-1 names=当前目标，影音，anchor.y4m
same paused clip
gallery-more ControlType.Button 更多 focus=True
gallery-add ControlType.Button 添加目录到资料库 focus=True
folder owned verified
rows gallery-list 图库项目 focus=0 ids=source-a|source-b names=图片，A.png，缩略图已就绪|图片，B.png，缩略图已就绪
retired add rejected
gallery-more ControlType.Button 更多 focus=True
gallery-library ControlType.Button 资料库 focus=True
rows library-records 本地资料库 · 全部 focus=0 ids=library-item-15|library-item-42 names=A.png|B.png
retired source rejected
same paused clip
nodes removed""".splitlines()

NOTE_ENTRY = """transport ControlType.Button 暂停 focus=True
transport ControlType.Button 播放 focus=True
open-palette ControlType.Button 命令面板 focus=True
dialog ControlType.Window 命令面板 background=hidden
palette-search ControlType.Edit 搜索命令和设置 focus=True
text 本机笔记与导出
palette-notes ControlType.Button 本机笔记与导出 focus=True
dialog ControlType.Window 本机笔记与导出 background=hidden
"""

NOTES = {
    "start": "live 101\n" + NOTE_ENTRY + """notes-status ControlType.StatusBar 没有找到笔记。 observed
notes-new ControlType.Button 新建通用笔记 focus=True
text 共同原文
notes-save ControlType.Button 保存作品 focus=True
notes-status ControlType.StatusBar 已保存。选择历史可查看全部笔记。 observed
document seed 1 / 1 8
notes-append ControlType.Button 追加一段 focus=True
text 首窗追加""",
    "peer": "live 202\n" + NOTE_ENTRY + """notes-status ControlType.StatusBar 已保存笔记按最新修订排列，草稿在最后。 observed
document seed 1 / 1 8
notes-append ControlType.Button 追加一段 focus=True
text 次窗追加
notes-save ControlType.Button 保存作品 focus=True
notes-status ControlType.StatusBar 已保存。选择历史可查看全部笔记。 observed
document original 1 / 1 12
notes-close ControlType.Button 关闭 focus=True""",
    "conflict": """live 101
draft retained
notes-save ControlType.Button 保存作品 focus=True
notes-status ControlType.StatusBar 作品已有更新或草稿。可将打开时的修订和本次编辑另存为副本，原作和已有草稿都会保留。 observed
draft retained
notes-save-copy ControlType.Button 另存冲突副本 focus=True
notes-status ControlType.StatusBar 已保存为冲突副本，保留原作。 observed
document copy 1 / 2 19
notes-next ControlType.Button 下一份 focus=True
document original 2 / 2 12
notes-close ControlType.Button 关闭 focus=True""",
    "history": "live 303\n" + NOTE_ENTRY + """notes-status ControlType.StatusBar 已保存笔记按最新修订排列，草稿在最后。 observed
document copy 1 / 2 19
notes-next ControlType.Button 下一份 focus=True
document original 2 / 2 12
notes-originals ControlType.Button 找回原文… focus=True
dialog ControlType.Window 检查未收录的原文和旧修订 background=hidden
notes-status ControlType.StatusBar 请核对原文。确认后仅将文字另存为通用草稿，原件保留。 observed
notes-original ControlType.Document 原文  1 / 1 seed readonly focus=True
notes-back ControlType.Button 返回 focus=True
document original 2 / 2 12
retired preview-confirm rejected
notes-originals ControlType.Button 找回原文… focus=True
dialog ControlType.Window 检查未收录的原文和旧修订 background=hidden
notes-status ControlType.StatusBar 请核对原文。确认后仅将文字另存为通用草稿，原件保留。 observed
notes-original ControlType.Document 原文  1 / 1 seed readonly focus=True
notes-restore-original ControlType.Button 确认另存为新草稿 focus=True
notes-status ControlType.StatusBar 已找回到新草稿，原件保留。 observed
document recovered 3 / 3 24
notes-close ControlType.Button 关闭 focus=True""",
    "restored": "live 404\n" + NOTE_ENTRY + """notes-status ControlType.StatusBar 已保存笔记按最新修订排列，草稿在最后。 observed
document copy 1 / 3 19
notes-next ControlType.Button 下一份 focus=True
document original 2 / 3 12
notes-next ControlType.Button 下一份 focus=True
document recovered 3 / 3 24
notes-recover ControlType.Button 保存此草稿为作品 available
notes-originals ControlType.Button 找回原文… focus=True
dialog ControlType.Window 检查未收录的原文和旧修订 background=hidden
notes-status ControlType.StatusBar 已有找回记录，请核对历史与草稿。 observed
notes-original ControlType.Document 原文  1 / 1 seed readonly focus=True
repeat recovery unavailable
notes-back ControlType.Button 返回 focus=True
document recovered 3 / 3 24
notes-close ControlType.Button 关闭 focus=True""",
}



class PhotoMarks(unittest.TestCase):
    def test_only_exact_two_photo_index_with_owned_folder_is_accepted(self):
        output = report(INDEX)
        probe.validate_index(77, output)
        for old, new in (("77 ", "78 "), ("item-42", "item-15"), ("item-42", "item-0"),
                         ("names=A.png|B.png", "names=B.png|A.png"), ("folder owned", "folder other"),
                         ("same paused", "new paused"), ("retired source rejected", "retired source accepted")):
            with self.subTest(old=old), self.assertRaises(RuntimeError):
                probe.validate_index(77, output.replace(old, new, 1))
        with self.assertRaises(RuntimeError):
            probe.validate_index(77, output + "77 unexpected\n")

    def test_scores_colors_and_rejection_history_are_distinct_even_after_reopening(self):
        for stage, wanted in (
            ("edit", [
                "未评分 · 无色标 · 保留", "评分 5 / 5 · 无色标 · 保留", "评分 5 / 5 · 蓝色 · 保留",
                "未评分 · 蓝色 · 保留", "未评分 · 蓝色 · 已淘汰", "未评分 · 蓝色 · 保留",
                "未评分 · 蓝色 · 已淘汰", "未评分 · 蓝色 · 保留", "未评分 · 无色标 · 保留",
                "评分 2 / 5 · 无色标 · 保留", "评分 2 / 5 · 绿色 · 保留", "未评分 · 蓝色 · 保留",
            ]),
            ("reopen", ["未评分 · 蓝色 · 保留", "评分 2 / 5 · 绿色 · 保留"]),
        ):
            rows = probe.expected_marks(stage)
            labels = [r for r in rows if r.startswith("marks-summary ")]
            self.assertEqual(labels, [f"marks-summary ControlType.Document {summary} observed" for summary in wanted])
            self.assertIn("retired a-button rejected", rows)
            self.assertIn("retired a-image rejected", rows)
            self.assertIn("retired a-zoom rejected", rows)
            successor = rows.index("input-status ControlType.StatusBar 3/3  已选媒体  B.png observed")
            self.assertEqual(rows[successor + 2:successor + 4],
                             ["retired a-image rejected", "retired a-zoom rejected"])
            self.assertGreater(rows.index("retired a-button rejected"), successor + 4)
            self.assertIn("input-status ControlType.StatusBar 2/3  已选媒体  A.png observed", rows)
            self.assertIn("input-status ControlType.StatusBar 3/3  已选媒体  B.png observed", rows)
            output = report(rows)
            probe.validate_marks(77, stage, output)
            for row in output.splitlines(True):
                for change in ("", row * 2, row.replace("77 ", "78 ", 1)):
                    with self.subTest(stage=stage, row=row), self.assertRaises(RuntimeError):
                        probe.validate_marks(77, stage, output.replace(row, change, 1))

    def test_clear_cannot_drop_color_undo_cannot_inherit_another_photo(self):
        output = report(probe.expected_marks("edit"))
        for old, new in (
            ("已清除评分，色标不变。", "照片标记已保存。"), ("未评分 · 蓝色", "未评分 · 无色标"),
            ("已淘汰", "保留"), ("marks-undo", "marks-redo"), ("marks-restore", "marks-reject"),
            ("marks-color-blue", "marks-color-green"), ("2/3  已选媒体  A.png", "2/3  已选媒体  B.png"),
            ("retired a-button rejected", "retired a-button accepted"),
            ("marks-rate-5", "marks-rate-2"), ("focus=True", "focus=False"),
        ):
            self.assertIn(old, output)
            with self.subTest(value=old), self.assertRaises(RuntimeError):
                probe.validate_marks(77, "edit", output.replace(old, new, 1))

    def test_only_setup_uses_the_existing_guarded_picker(self):
        def stripped(source):
            return "\n".join(line.lstrip(" ") for line in source.split("\n"))

        setup = probe.helper("index")
        self.assertIn(stripped(probe.library.PICKER), stripped(setup))
        self.assertIn(stripped(probe.library.PICKER_API), stripped(setup))
        self.assertIn('Control(child, 1, "Button")', setup)
        self.assertIn('Control(child, 1152, "Edit")', setup)
        self.assertEqual(setup.count("$picker.Accept($album)"), 1)
        self.assertLess(setup.index("$picker.Matches($album)"), setup.index("$picker.Accept($album)"))
        self.assertEqual(setup.count("\n    Add-Album\n"), 1)
        self.assertNotIn("Invoke-IrisButton $star", setup)
        original = probe.library.helper("recover")
        with patch.object(probe.library, "helper", return_value=stripped(original)):
            self.assertEqual(stripped(probe.helper("index")), stripped(setup))
        with patch.object(probe.library, "helper", return_value=original + probe.library.RECOVER):
            with self.assertRaisesRegex(RuntimeError, "unrecognized"):
                probe.helper("index")
        for stage in ("index", "edit", "reopen", "start", "peer", "conflict", "history", "restored"):
            script = probe.helper(stage)
            self.assertLess(len(subprocess.list2cmdline(["powershell.exe", "-Command", script]).encode("utf-16-le")),
                            62000)
            self.assertNotRegex(script, r"RootElement|SetForegroundWindow|SendKeys|SendInput|AttachThreadInput|"
                                        r"Get-Process|Stop-Process|Invoke-Expression|Start-Process|CopyFromScreen")
            if stage != "index":
                self.assertNotIn("Add-Album", script)
                self.assertNotIn("FileNameControlHost", script)
                self.assertNotRegex(script, r"notes-export|notes-copy|notes-discard")
        with self.assertRaises(RuntimeError):
            probe.helper("unknown")
        with patch.object(probe.library, "helper", return_value="no known setup"):
            with self.assertRaisesRegex(RuntimeError, "unrecognized"):
                probe.helper("index")

    def test_unsupported_platform_stops_before_launch(self):
        with patch.object(probe.sys, "platform", "darwin"), patch.object(subprocess, "Popen") as spawn:
            with self.assertRaisesRegex(RuntimeError, "Windows"):
                probe.run(Path("missing.exe"))
            spawn.assert_not_called()

    def test_both_note_revisions_survive_and_draft_is_not_silently_overwritten(self):
        state = {}
        for stage, body in NOTES.items():
            text = report(body.splitlines())
            for row in text.splitlines(True):
                for change in ("", row * 2, row.replace("77 ", "76 ", 1)):
                    with self.subTest(stage=stage, row=row), self.assertRaises(RuntimeError):
                        probe.validate_notes(77, stage, text.replace(row, change, 1), state)
            state, hwnd = probe.validate_notes(77, stage, text, state)
            self.assertEqual(hwnd, dict(start=101, peer=202, conflict=101, history=303, restored=404)[stage])
        self.assertEqual(state, dict(live=101, seed=8, peer=202, original=12, copy=19, recovered=24))
        for stage, old, new in (
            ("start", "text 首窗追加", "text 次窗追加"),
            ("peer", "live 202", "live 101"),
            ("peer", "seed 1 / 1 8", "seed 1 / 1 9"),
            ("peer", "original 1 / 1 12", "original 1 / 1 7"),
            ("conflict", "live 101", "live 202"),
            ("conflict", "draft retained", "draft replaced"),
            ("conflict", "notes-save-copy", "notes-save"),
            ("conflict", "copy 1 / 2 19", "copy 1 / 1 19"),
            ("conflict", "copy 1 / 2 19", "copy 1 / 2 12"),
            ("conflict", "original 2 / 2 12", "original 2 / 2 8"),
            ("history", "copy 1 / 2 19", "copy 1 / 2 20"),
            ("history", "original 2 / 2 12", "original 2 / 2 8"),
            ("history", "original 2 / 2 12", "copy 1 / 2 19"),
            ("history", "旧修订 background=hidden", "旧修订 background=visible"),
            ("history", "seed readonly", "original editable"),
            ("history", "retired preview-confirm rejected", "retired preview-confirm accepted"),
            ("history", "notes-restore-original", "notes-save"),
            ("history", "recovered 3 / 3 24", "recovered 3 / 3 19"),
            ("restored", "copy 1 / 3 19", "copy 1 / 3 24"),
            ("restored", "original 2 / 3 12", "original 2 / 3 8"),
            ("restored", "recovered 3 / 3 24", "recovered 3 / 3 25"),
            ("restored", "recovered 3 / 3 24", "recovered 3 / 4 24"),
            ("restored", "保存此草稿为作品 available", "保存此草稿为作品 disabled"),
            ("restored", "repeat recovery unavailable", "notes-restore-original ControlType.Button"),
            ("restored", "原文  1 / 1", "原文  1 / 2"),
        ):
            with self.subTest(stage=stage, wrong=new), self.assertRaises(RuntimeError):
                state = {}
                for step, body in NOTES.items():
                    if step == stage:
                        body = body.replace(old, new, 1)
                    state, _ = probe.validate_notes(77, step, report(body.splitlines()), state)

    def _exercise(self, root, fault=None):
        binary = root / "ordinary.exe"
        selector = ["--profile-dir", root / "普通资料"]
        media = root / "media"
        anchor = media / "anchor.y4m"
        photos = [media / "album" / name for name in ("A.png", "B.png")]
        env = probe.restart.environment("windows", root, {"SYSTEMROOT": "windows", "IRIS_DATA_DIR": "other"})
        self.started, self.closed, self.stages, self.opens = [], [], [], []
        ids = (41, 45, 51, 77, 98, 129)
        self.checks = 0

        def spawn(argv, **kw):
            n = len(self.started)
            self.assertEqual(argv, [binary, *selector, "--", anchor, *(photos if n in (1, 2) else [])])
            self.assertEqual((kw["cwd"], kw["env"]), (root, env))
            proc = MagicMock(pid=ids[n])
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
            self.assertEqual((kw["cwd"], kw["env"], kw["timeout"]), (root, env, 15))
            self.assertEqual(argv[0], binary)
            if argv[1:] == ["--probe-video"]:
                err = b"requires a clip" if fault == "devtools" else b"usage: iris "
                return subprocess.CompletedProcess(argv, 1, stdout=b"", stderr=b"iris-next-dev: " + err)
            self.assertEqual(argv[1:3], selector)
            if argv[3] == "--init-profile":
                selected = selector[1] / "iris-next"
                selected.mkdir()
                (selected / "profile.id").write_bytes(b"generated")
                text = b"iris-next: profile initialized\n"
            elif argv[3] == "--verify-profile":
                self.assertEqual(self.started[-1].poll(), 0)
                self.checks += 1
                text = b"iris-next: profile verified\n"
            else:
                self.assertEqual(argv[3:], ["--", anchor])
                self.assertEqual(self.started[-1].pid, 77)
                self.assertIsNone(self.started[-1].poll())
                self.opens.append(anchor)
                text = b""
            return subprocess.CompletedProcess(argv, 0, stdout=text, stderr=b"")

        def ui(argv, cwd, local, timeout):
            self.assertEqual((cwd, local["USERPROFILE"], local["TEMP"]), (root, str(root), str(root)))
            self.assertNotIn("IRIS_DATA_DIR", local)
            self.assertIn("-NonInteractive", argv)
            pid = self.started[-1].pid
            self.assertEqual(local["IRIS_UIA_PID"], str(pid))
            if argv[-1] == probe.library.forward.UIA:
                self.assertEqual(timeout, 20)
                target = int(local["IRIS_UIA_CLOSE"])
                count = int(local["IRIS_UIA_COUNT"])
                self.closed.append((pid, count, target))
                return f"{pid} {target} closed\n"
            stage = ["index", "edit", "reopen", *NOTES][len(self.stages)]
            self.stages.append(stage)
            self.assertEqual(argv[-1], probe.helper(stage))
            self.assertEqual(local["IRIS_UIA_PRIOR"], "101" if stage in ("peer", "conflict") else "0")
            self.assertEqual(timeout, 60)
            if stage == "index":
                if fault == "wrong roots":
                    return report(INDEX, pid).replace("item-42", "item-15")
                return report(INDEX, pid)
            if stage in ("edit", "reopen"):
                if fault == "picker leaked":
                    raise RuntimeError("unexpected dialog")
                if fault == "media":
                    photos[1].write_bytes(b"replacement")
                return report(probe.expected_marks(stage), pid)
            result = report(NOTES[stage].splitlines(), pid)
            if stage == "peer":
                if fault == "same window":
                    return result.replace("live 202", "live 101")
                if fault == "exited":
                    self.started[-1].returncode = 1
                if fault == "timeout":
                    raise RuntimeError("UIA timeout")
            if stage == "conflict":
                if fault == "vanished":
                    return result.replace("draft retained", "draft lost")
                works = selector[1] / "iris-next" / "works"
                works.mkdir()
                for i, body in enumerate(("共同原文", "共同原文\n\n首窗追加", "共同原文\n\n次窗追加")):
                    if fault == "wrong seed" and i == 0:
                        body = "另一份原文"
                    (works / f"{i}.md").write_bytes(body.encode())
            if stage == "history" and fault == "wrong copy":
                return result.replace("1 / 2 19", "1 / 2 12")
            if stage == "history" and fault == "rewritten":
                (selector[1] / "iris-next/works/0.md").write_bytes(b"replaced")
            if stage == "history" and fault == "renamed":
                work = selector[1] / "iris-next/works/0.md"
                work.rename(work.with_name("moved.md"))
            if stage == "restored" and fault == "duplicate":
                return result.replace("repeat recovery unavailable", "repeat recovery offered")
            if stage == "restored" and fault == "new work":
                (selector[1] / "iris-next/works/extra.md").write_bytes("共同原文".encode())
            return result

        with (
            patch.object(subprocess, "Popen", side_effect=spawn),
            patch.object(subprocess, "run", side_effect=command),
            patch.object(probe.restart, "check_initialized"),
            patch.object(probe.profile, "_command", side_effect=ui),
        ):
            probe.Trial(binary, root, env).exercise()

    def test_releases_each_lease_and_closes_only_the_intended_owned_window(self):
        with tempfile.TemporaryDirectory() as temp:
            self._exercise(Path(temp).resolve())
        self.assertEqual(self.checks, 6)
        self.assertEqual(len(self.opens), 1)
        self.assertEqual(self.closed, [(77, 2, 202), (77, 1, 101), (98, 1, 303), (129, 1, 404)])
        for player in self.started:
            player.kill.assert_not_called()

    def test_wrong_detached_revision_or_renamed_original_stops_before_next_launch(self):
        for fault, stop in (("wrong seed", "conflict"), ("renamed", "history")):
            with self.subTest(fault=fault), tempfile.TemporaryDirectory() as temp:
                with self.assertRaisesRegex(RuntimeError, "detached original|immutable works"):
                    self._exercise(Path(temp).resolve(), fault)
                self.assertEqual(self.stages[-1], stop)
                self.assertEqual(self.checks, len(self.started))
                for player in self.started:
                    player.kill.assert_not_called()

    def test_failures_do_not_retry_or_touch_another_window(self):
        for fault in ("devtools", "wrong roots", "picker leaked", "media", "same window",
                      "exited", "timeout", "vanished", "wrong copy", "rewritten", "duplicate", "new work"):
            with self.subTest(fault=fault), tempfile.TemporaryDirectory() as temp:
                with self.assertRaises(RuntimeError):
                    self._exercise(Path(temp).resolve(), fault)
                self.assertLessEqual(len(self.opens), 1)
                self.assertEqual(self.stages.count("index"), int(fault != "devtools"))
                if fault not in ("vanished", "wrong copy", "rewritten", "duplicate", "new work"):
                    self.assertFalse(self.closed)
                if fault == "rewritten":
                    self.assertNotIn("restored", self.stages)
                for stage in ("history", "restored"):
                    self.assertLessEqual(self.stages.count(stage), 1)
                if fault == "exited":
                    self.started[-1].kill.assert_not_called()
                if fault == "devtools":
                    self.assertFalse(self.started)
                for player in self.started:
                    self.assertIsNotNone(player.poll())


if __name__ == "__main__":
    unittest.main()
