"""Offline only. No real UI, guest execution, signing or input dispatch."""
from contextlib import redirect_stderr
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch
import zipfile

import windows as probe


STAGES = ("deny", "empty", "install", "pick", "reopen")


def transcript(pid, stage):
    rows = [f"{pid} {line}" for line in probe.expected(stage)]
    if stage == "install":
        rows.append(f"{pid} ready 7123")
    return rows


class ObservationTests(unittest.TestCase):
    def test_missing_retired_wrong_owner_reordered_or_repeated_is_not_evidence(self):
        for stage in STAGES:
            rows = transcript(57, stage)
            prior = probe.validate(57, stage, "\n".join(rows))
            self.assertEqual(prior, "7123" if stage == "install" else None)
            for index in range(len(rows)):
                with self.assertRaises(RuntimeError):
                    probe.validate(57, stage, "\n".join(rows[:index] + rows[index + 1:]))
            for changed in (rows[::-1], rows + rows[-1:], transcript(58, stage)):
                with self.assertRaises(RuntimeError):
                    probe.validate(57, stage, "\n".join(changed))
        for identity in ("0", "-1", "7123 trailing", "0" * 30):
            rows = transcript(57, "install")
            rows[-1] = f"57 ready {identity}"
            with self.assertRaises(RuntimeError):
                probe.validate(57, "install", "\n".join(rows))
        output = "\n".join(transcript(57, "pick"))
        for text in ("0/2/40", "0/11.9/40"):
            with self.assertRaises(RuntimeError):
                probe.validate(57, "pick", output.replace("0/12/40", text))

    def test_study_authorization_and_picker_remain_owned(self):
        script = probe.helper("install")
        self.assertIn("if ($id -ceq 'plugins-run-option-0') {\nSend-IrisKey 13", script)
        self.assertIn("✓ 读取字幕片段", script)
        self.assertIn("FocusPart", probe.helper("pick"))

    def test_visible_owned_target_only_and_all_functions_supplied(self):
        for stage in STAGES:
            script = probe.helper(stage)
            self.assertLess(len(subprocess.list2cmdline([script]).encode("utf-16-le")) // 2, 32000)
            self.assertNotRegex(script, r"(?i)SendKeys|SendInput|Clipboard|SetForegroundWindow|RootElement|WebRequest")
            self.assertIn("Assert-IrisOwner $button", script)
            self.assertIn("Active($handle, $player.Id)", script)
            calls = set(re.findall(
                r"(?:Invoke|Assert|Read|Send|Get|Pause|Write|Wait|Find|Test|Press|Absent|Current|Next|Check|Review|Expected|Pick)-\w+",
                script))
            self.assertLessEqual(calls, set(re.findall(r"function (\w+-\w+)", script)))
            self.assertEqual("CloseMainWindow()" in script, stage != "install")
            self.assertEqual("Pick-Keymap" in script, stage == "pick")
        deny = probe.helper("deny")
        self.assertNotIn("Press-Study 'plugins-install-confirm'", deny)
        self.assertIn("无法访问测试资料", deny)
        install = probe.helper("install")
        self.assertIn("包 SHA-256 · ", install)
        self.assertIn("Press-Study 'plugins-run-option-0' '+ 读取字幕片段'", install)
        self.assertNotIn("Press-Study 'plugins-run-option-1'", install)
        pick = probe.helper("pick")
        for guard in ("$handle.ToInt64() -ne [long]$env:IRIS_UIA_PRIOR", "GetLastActivePopup(main) == popup",
                      "Active(popup, pid)", "Modified() && Matches(path)", "Read-FolderField 'post'",
                      "选择本地转写 SRT", "Test-IrisRetired 'jump'", "chapter.srt", "ReadOnly"):
            self.assertIn(guard, pick)
        self.assertLess(pick.index("Press-Study 'study-save'"), pick.index("Press-Study 'study-srt-jump'"))
        self.assertIn("Expected-Quote", probe.helper("reopen"))
        self.assertIn("当前媒体笔记  1 / 1", probe.helper("reopen"))
        with patch.object(probe.library, "PICKER_API", ""):
            with self.assertRaises(RuntimeError):
                probe.helper("pick")
        with self.assertRaises(RuntimeError):
            probe.helper("other")

    def test_incomplete_input_cannot_downgrade_and_no_desktop_means_no_process(self):
        with patch.object(probe, "run") as launch, redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit):
                probe.main(["--bin", "unavailable", "--notebook-package", "unreviewed"])
            launch.assert_not_called()
        with patch.object(probe.sys, "platform", "darwin"), patch.object(tempfile, "mkdtemp") as root:
            with self.assertRaisesRegex(RuntimeError, "Windows"):
                probe.run(Path("unavailable"))
            root.assert_not_called()

    def test_extended_path_and_temp_root_preserve_operational_errors_and_fail_closed(self):
        self.assertEqual(
            probe._extended_path(r"C:\Users\Vicon User\iris-uia-1"),
            r"\\?\C:\Users\Vicon User\iris-uia-1",
        )
        self.assertEqual(
            probe._extended_path(r"\\?\C:\Users\Vicon User\iris-uia-1"),
            r"\\?\C:\Users\Vicon User\iris-uia-1",
        )
        self.assertEqual(
            probe._extended_path(r"\\server\share\iris-uia-1"),
            r"\\?\UNC\server\share\iris-uia-1",
        )
        self.assertEqual(probe._extended_path("/tmp/iris-uia-1"), "/tmp/iris-uia-1")

        # Cleanup runs via _extended_path and fails closed when the body succeeds.
        cleanup_err = OSError(145, "directory not empty")
        with patch.object(probe, "_remove_tree", side_effect=cleanup_err) as remove:
            with self.assertRaises(OSError) as raised:
                with probe._temp_root(prefix="iris-uia-test-") as root:
                    created = root
                    self.assertTrue(root.is_dir())
            self.assertIs(raised.exception, cleanup_err)
            remove.assert_called_once_with(created)
        probe._remove_tree(created)
        self.assertFalse(created.exists())

        # An operational error from the body must not be masked by a cleanup OSError.
        with patch.object(probe, "_remove_tree", side_effect=cleanup_err) as remove:
            with self.assertRaisesRegex(RuntimeError, "install study UIA failed"):
                with probe._temp_root(prefix="iris-uia-test-") as root:
                    created = root
                    raise RuntimeError("install study UIA failed (UIA dialog line 64)")
            remove.assert_called_once_with(created)
        probe._remove_tree(created)
        self.assertFalse(created.exists())

        # Windows cleanup passes the \\?\ path to shutil.rmtree.
        with patch.object(probe.shutil, "rmtree") as rmtree:
            probe._remove_tree(r"C:\Users\Vicon User\iris-uia-long")
        rmtree.assert_called_once()
        self.assertEqual(rmtree.call_args.args[0], r"\\?\C:\Users\Vicon User\iris-uia-long")


class SessionTests(unittest.TestCase):
    def exercise(self, *, notebook=True, fault=""):
        binary = Path(__file__).resolve()
        host = Path(probe.__file__).resolve()
        self.events, self.players = [], []
        package = Path(self.enterContext(tempfile.TemporaryDirectory())) / "independent.irisplugin"
        wasm = b"\0asm\x01\0\0\0notebook"
        with zipfile.ZipFile(package, "w") as archive:
            archive.writestr("plugin.wasm", wasm)
            archive.writestr("plugin.json", json.dumps(dict(id="studio.notebook", version="0.0.1", entry="plugin.wasm")))
        digest = sha256(package.read_bytes()).hexdigest()
        sample = probe.replay.Candidate("studio.notebook", package, digest,
                                        "0" * 64 if fault == "module" else sha256(wasm).hexdigest())

        def inspect(path, root, env, fixture, action):
            self.assertEqual(path, binary)
            self.assertEqual(fixture.parent, root)
            self.assertEqual(set((root / "media").iterdir()), {root / "media/clip.y4m"})
            if action == "init":
                self.root, self.fixture = root, fixture
                (fixture / "iris-next").mkdir(parents=True)
                return dict(library=0, progress=0, revision=0)
            self.assertEqual(action, "import")
            return dict(library=0 if fault == "import" else 2, progress=0, revision=1)

        def emit(path, name, root, env):
            self.assertEqual((path, name, root), (host, "install_learning_fixture", self.root))
            self.assertEqual(self.events, ["deny", "empty"])
            self.assertEqual(env["IRIS_LEARNING_SHA256"], digest)
            self.assertEqual(env["IRIS_LEARNING_WASM_SHA256"], sample.wasm_digest)
            out = Path(env["IRIS_LEARNING_FIXTURE_DIR"])
            self.assertEqual(out.parent, self.root)
            self.assertFalse(any(out.iterdir()))
            (out / "release").mkdir()
            (out / "trust").mkdir()
            (out / "release" / probe.ARCHIVE).write_bytes(
                b"wrong" if fault == "replaced" else package.read_bytes())

        def launch(args, *, cwd, env, **streams):
            self.assertEqual(cwd, self.root)
            self.assertEqual(args, [binary, "--dev-profile", self.fixture, self.root / "media/clip.y4m"])
            self.assertEqual(set(streams.values()), {subprocess.DEVNULL})
            for name in ("HOME", "TEMP", "USERPROFILE", "APPDATA", "LOCALAPPDATA"):
                self.assertEqual(env[name], str(self.root))
            self.assertFalse(any(key.startswith("IRIS_") for key in env))
            player = MagicMock(pid=541 + len(self.players))
            player.wait.return_value = 1 if fault == "exit" else 0
            player.poll.return_value = None
            self.players.append(player)
            return player

        def command(command, cwd, env, timeout):
            stage = STAGES[len(self.events)]
            self.events.append(stage)
            self.assertEqual(command[-1], probe.helper(stage))
            pid = self.players[-1].pid
            self.assertEqual(env["IRIS_UIA_PID"], str(pid))
            self.assertEqual(env["IRIS_UIA_PRIOR"], "7123" if stage == "pick" else "0")
            self.assertEqual(env["IRIS_UIA_CLIP"], sha256((cwd / "media/clip.y4m").read_bytes()).hexdigest())
            if stage in ("deny", "empty"):
                self.assertFalse((self.fixture / "trust").exists())
            if stage in ("install", "pick"):
                self.assertEqual(env["IRIS_UIA_ARCHIVE"].replace(" ", ""), digest)
                self.assertEqual((cwd / "input/chapter.srt").read_bytes(), probe.SRT)
            if stage == "pick":
                if fault == "timeout":
                    raise subprocess.TimeoutExpired("private contents", timeout)
                if fault == "changed":
                    (cwd / "input/chapter.srt").write_bytes(b"replaced")
            if stage == "reopen":
                self.assertFalse((cwd / "input/chapter.srt").exists())
            if stage != "install":
                self.players[-1].poll.return_value = self.players[-1].wait.return_value
            if stage == "install" and fault == "owner":
                return "private contents"
            return "\n".join(transcript(pid, stage))

        env = {"SYSTEMROOT": str(binary.parent), "IRIS_UIA_PID": "12", "IRIS_LEARNING_ID": "other"}
        with patch.dict(os.environ, env), patch.object(probe.sys, "platform", "win32"), \
             patch.object(probe.replay, "exact", side_effect=emit) as host_run, \
             patch.object(probe.profile, "_inspect", side_effect=inspect), \
             patch.object(probe.profile, "_command", side_effect=command), \
             patch.object(subprocess, "Popen", side_effect=launch), patch("builtins.print"):
            probe.run(binary, host if notebook else None, sample if notebook else None)
            self.assertEqual(host_run.call_count, int(notebook))
        self.assertFalse(self.root.exists())

    def test_denial_and_clean_reopen_even_without_a_package(self):
        self.exercise(notebook=False)
        self.assertEqual(self.events, ["deny", "empty"])
        self.assertEqual(len(self.players), 2)

    def test_exact_local_fixture_same_live_window_and_new_process_for_history(self):
        self.exercise()
        self.assertEqual(self.events, list(STAGES))
        self.assertEqual(len(self.players), 4)
        for player in self.players:
            player.wait.assert_called_once_with(timeout=3)
            player.kill.assert_not_called()

    def test_failures_stop_before_another_action_and_suppress_raw_contents(self):
        for fault, count in (("module", 0), ("import", 0), ("replaced", 2), ("owner", 3),
                             ("timeout", 4), ("changed", 4), ("exit", 1)):
            with self.subTest(fault=fault):
                with self.assertRaises((ValueError, RuntimeError)) as error:
                    self.exercise(fault=fault)
                self.assertNotIn("private contents", str(error.exception))
                self.assertEqual(self.events, list(STAGES[:count]))
                if count:
                    self.assertFalse(self.root.exists())
                if fault in ("timeout", "owner"):
                    self.players[-1].kill.assert_called_once_with()
                    self.players[-1].wait.assert_called_once_with(timeout=5)


if __name__ == "__main__":
    unittest.main()
