"""Independent failure cases for ordinary Windows library photos."""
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
tools ControlType.Button 展开右栏 focus=True
rows gallery-list 图库项目 focus=0 ids=gallery-option-1 names=当前目标，影音，anchor.y4m
same paused clip
gallery-more ControlType.Button 列表选项 focus=True
gallery-add ControlType.Button 添加目录到资料库 focus=True
folder owned verified
rows gallery-list 图库项目 focus=0 ids=source-a|source-b names=图片，A.png，缩略图已就绪|图片，B.png，缩略图已就绪
retired add rejected
gallery-more ControlType.Button 列表选项 focus=True
gallery-library ControlType.Button 资料库 focus=True
rows library-records 本地资料库 · 全部 focus=0 ids=library-item-15|library-item-42 names=A.png|B.png
retired source rejected
same paused clip
nodes removed""".splitlines()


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
        for stage in ("index", "edit", "reopen"):
            script = probe.helper(stage)
            self.assertLess(len(subprocess.list2cmdline(["powershell.exe", "-Command", script]).encode("utf-16-le")),
                            62000)
            self.assertNotRegex(script, r"RootElement|SetForegroundWindow|SendKeys|SendInput|AttachThreadInput|"
                                        r"Get-Process|Stop-Process|Invoke-Expression|Start-Process|CopyFromScreen")
            if stage != "index":
                self.assertNotIn("Add-Album", script)
                self.assertNotIn("FileNameControlHost", script)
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

    def _exercise(self, root, fault=None):
        binary = root / "ordinary.exe"
        selector = ["--profile-dir", root / "普通资料"]
        media = root / "media"
        anchor = media / "anchor.y4m"
        photos = [media / "album" / name for name in ("A.png", "B.png")]
        env = probe.restart.environment("windows", root, {"SYSTEMROOT": "windows", "IRIS_DATA_DIR": "other"})
        self.started, self.stages = [], []
        ids = (41, 45, 51)
        self.checks = 0

        def spawn(argv, **kw):
            n = len(self.started)
            self.assertEqual(argv, [binary, *selector, "--", anchor, *(photos if n else [])])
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
            else:
                self.assertEqual(argv[3:], ["--verify-profile"])
                self.assertEqual(self.started[-1].poll(), 0)
                self.checks += 1
                text = b"iris-next: profile verified\n"
            return subprocess.CompletedProcess(argv, 0, stdout=text, stderr=b"")

        def ui(argv, cwd, local, timeout):
            self.assertEqual((cwd, local["USERPROFILE"], local["TEMP"]), (root, str(root), str(root)))
            self.assertNotIn("IRIS_DATA_DIR", local)
            self.assertIn("-NonInteractive", argv)
            pid = self.started[-1].pid
            self.assertEqual(local["IRIS_UIA_PID"], str(pid))
            stage = ["index", "edit", "reopen"][len(self.stages)]
            self.stages.append(stage)
            self.assertEqual(argv[-1], probe.helper(stage))
            self.assertEqual(timeout, 60)
            if stage == "index":
                if fault == "wrong roots":
                    return report(INDEX, pid).replace("item-42", "item-15")
                return report(INDEX, pid)
            if fault == "picker leaked":
                raise RuntimeError("unexpected dialog")
            if fault == "media":
                photos[1].write_bytes(b"replacement")
            if fault == "marks lost" and stage == "reopen":
                return report(probe.expected_marks("edit"), pid)
            return report(probe.expected_marks(stage), pid)

        with (
            patch.object(subprocess, "Popen", side_effect=spawn),
            patch.object(subprocess, "run", side_effect=command),
            patch.object(probe.restart, "check_initialized"),
            patch.object(probe.profile, "_command", side_effect=ui),
        ):
            probe.Trial(binary, root, env).exercise()

    def test_each_lease_is_released_before_the_next_launch(self):
        with tempfile.TemporaryDirectory() as temp:
            self._exercise(Path(temp).resolve())
        self.assertEqual(self.stages, ["index", "edit", "reopen"])
        self.assertEqual(self.checks, 3)
        for player in self.started:
            player.kill.assert_not_called()

    def test_failures_do_not_retry_or_launch_again(self):
        for fault, launches in (("devtools", 0), ("wrong roots", 1), ("picker leaked", 2),
                                ("media", 2), ("marks lost", 3)):
            with self.subTest(fault=fault), tempfile.TemporaryDirectory() as temp:
                with self.assertRaises(RuntimeError):
                    self._exercise(Path(temp).resolve(), fault)
                self.assertEqual(len(self.started), launches)
                self.assertEqual(self.stages.count("index"), int(fault != "devtools"))
                for player in self.started:
                    self.assertIsNotNone(player.poll())


if __name__ == "__main__":
    unittest.main()
