"""Independent offline counterexamples for the ordinary Windows folder-skip probe."""
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch

if __package__:
    from . import probe_folder_skip_uia as probe
else:
    import probe_folder_skip_uia as probe


def button(key, label):
    return f"{key} ControlType.Button {label} focus=True"


PAUSE = button("transport", "暂停")
PLAY = button("transport", "播放")
LAUNCH = button("open-palette", "命令面板")
SEARCH = "palette-search ControlType.Edit 搜索命令和设置 focus=True"
COMMANDS = "dialog ControlType.Window 命令面板 background=hidden"
SETTINGS = "dialog ControlType.Window 设置 background=hidden"
OPEN = [LAUNCH, COMMANDS, SEARCH, "text open_settings",
        button("palette-open_settings", "打开设置…"), SETTINGS, SEARCH, "text 本目录"]
CLOSE = [button("palette-back", "返回"), COMMANDS, button("palette-back", "关闭"), LAUNCH]
EMPTY = "choices intro outro"
INTRO = "choices intro outro clear-intro undo"
BOTH = "choices intro outro clear-intro clear-outro clear"
SAVED = "media-status ControlType.StatusBar 本目录的跳过规则已保存 observed"


def rules(intro, outro, ids):
    return [f"folder-skip-intro ControlType.Button 本目录 · 跳过片头至当前位置（现为 {intro} 秒） observed",
            f"folder-skip-outro ControlType.Button 本目录 · 从当前位置跳过片尾（现为 {outro} 秒） observed",
            ids]


def review(action, label, before, after, cancel=False):
    rows = [
        button("folder-skip-" + action, label),
        "dialog ControlType.Window 核对本目录的片头片尾 background=hidden",
        "palette-review ControlType.Document 核对本目录的片头片尾 focus=True",
        f"review 只应用于当前目录「剧集 A」中的视频，不含子目录。|片头　{before[0]} 秒 → {after[0]} 秒"
        f"|片尾倒数　{before[1]} 秒 → {after[1]} 秒",
        button("palette-cancel", "取消"),
    ]
    if cancel:
        return rows + [SETTINGS, rows[0], "retired apply rejected", *rules(0, 0, EMPTY), *CLOSE]
    return rows + [button("palette-apply", "确认应用"), LAUNCH, SAVED]


def seek(value, total):
    return f"position ControlType.Slider 播放进度 0/{value}/{total}"


def samples():
    set_intro = ("intro", "本目录 · 跳过片头至当前位置（现为 0 秒）", (0, 0), (15, 0))
    clear = review("clear", "本目录 · 清除片头片尾规则", (15, 12), (0, 0))
    save = [
        "clock open 1.400/40 1830", seek(15.5, 40), *OPEN, *rules(0, 0, EMPTY),
        *review(*set_intro, cancel=True), *OPEN, *rules(0, 0, EMPTY),
        *review(*set_intro), seek(27.5, 40), *OPEN, *rules(15, 0, INTRO),
        *review("outro", "本目录 · 从当前位置跳过片尾（现为 0 秒）", (15, 0), (15, 12)),
        *OPEN, *rules(15, 12, BOTH + " undo"), *CLOSE,
    ]
    next_episode = [
        "clock open 16.400/46 2040", *OPEN, *rules(15, 12, BOTH), *CLOSE,
        seek(4.5, 46), PLAY, PAUSE, PLAY, "clock manual-intro 5.600/46 1330",
        seek(36.5, 46), PLAY, PAUSE, PLAY, "clock manual-credits 37.700/46 1440",
        seek(31.5, 46), PLAY, PAUSE, "clock crossing 33.400/46 2005",
        button("transport", "重新播放"), "clock end 46.000/46 2670",
    ]
    erase = [
        "clock open 15.700/44 1630", *OPEN, *rules(15, 12, BOTH), *clear,
        *OPEN, *rules(0, 0, EMPTY + " undo"),
        *review("undo", "本目录 · 撤销上一次跳过规则更改", (0, 0), (15, 12)),
        *OPEN, *rules(15, 12, BOTH), *clear, *OPEN, *rules(0, 0, EMPTY + " undo"), *CLOSE,
    ]
    empty = [*OPEN, *rules(0, 0, EMPTY), *CLOSE]
    stages = {
        "save": save,
        "nested": ["clock open 1.300/52 1690", *empty],
        "next": next_episode,
        "erase": erase,
        "cleared": ["clock open 1.100/48 1350", *empty],
    }
    return {name: [PAUSE, PLAY, *rows, "nodes removed"] for name, rows in stages.items()}


def encode(rows, pid=42):
    return "".join(f"{pid} {row}\n" for row in rows)


class FolderSkipTests(unittest.TestCase):
    def test_only_an_exact_ordered_trace_from_the_requested_process_counts(self):
        for stage, rows in samples().items():
            with self.subTest(stage=stage):
                probe.validate(42, stage, encode(rows))
            for i in range(len(rows)):
                for edit in ([], [rows[i]] * 2, [rows[i] + " stale"]):
                    with self.subTest(stage=stage, i=i), self.assertRaises(RuntimeError):
                        probe.validate(42, stage, encode(rows[:i] + edit + rows[i+1:]))
            for text in (encode(rows, 43), "", encode(rows) + "42 extra\n",
                         encode(rows).replace("42 ", "43 ", 1)):
                with self.assertRaises(RuntimeError):
                    probe.validate(42, stage, text)
        for pid, stage in ((True, "save"), (0, "next"), (42, "unknown")):
            with self.assertRaises(RuntimeError):
                probe.validate(pid, stage, "")

    def test_natural_playback_old_episodes_and_inexact_cuts_do_not_pass(self):
        for phase, old, new in [
            ("save", "片头　0 秒 → 15 秒", "片头　0 秒 → 16 秒"),
            ("save", "片尾倒数　0 秒 → 12 秒", "片尾倒数　0 秒 → 13 秒"),
            ("save", "剧集 A", "剧集 B"), ("save", "retired apply rejected", SAVED),
            ("nested", "1.300/52 1690", "15.300/52 1690"),
            ("nested", "1.300/52 1690", "0.000/52 1690"),
            ("next", "16.400/46 2040", "16.400/46 16500"),
            ("next", "16.400/46 2040", "14.800/46 2040"),
            ("next", "16.400/46 2040", "24.400/46 2040"),
            ("next", "16.400/46", "16.400/40"), ("next", "16.400/46", "NaN/46"),
            ("next", "5.600/46", "15.600/46"), ("next", "37.700/46", "46.000/46"),
            ("next", "33.400/46", "34.500/46"), ("next", "33.400/46", "31.500/46"),
            ("next", "46.000/46 2670", "45.900/46 2670"),
            ("next", "46.000/46 2670", "46.000/46 14500"),
            ("next", "46.000/46 2670", "46.000/46 2000"),
            ("next", "重新播放", "播放"), ("erase", "choices intro outro undo", EMPTY),
            ("erase", "片尾倒数　0 秒 → 12 秒", "片尾倒数　0 秒 → 0 秒"),
            ("cleared", "1.100/48", "15.100/48"), ("cleared", EMPTY, EMPTY + " undo"),
        ]:
            with self.subTest(phase=phase, old=old, new=new):
                original = encode(samples()[phase])
                self.assertIn(old, original)
                with self.assertRaises(RuntimeError):
                    probe.validate(42, phase, original.replace(old, new, 1))

    def test_synthetic_episodes_have_distinct_clocks_and_nested_names(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            paths = probe.make_inputs(root)
            self.assertEqual(list(paths), ["save", "nested", "next", "erase", "cleared"])
            for stage, seconds in zip(paths, (40, 52, 46, 44, 48), strict=True):
                path = paths[stage]
                self.assertTrue(path.is_relative_to(root / "media"))
                header, body = path.read_bytes().split(b"\n", 1)
                self.assertEqual(header, b"YUV4MPEG2 W32 H16 F10:1 Ip A1:1 C420jpeg")
                self.assertEqual(body.count(b"FRAME\n"), seconds * 10)
                self.assertEqual(len(body), seconds * 10 * (6 + 32 * 16 * 3 // 2))
            self.assertEqual(paths["next"].name, paths["nested"].name)
            self.assertEqual(paths["next"].parent.name, paths["nested"].parent.name)
            self.assertEqual(paths["next"].parent, paths["nested"].parent.parent)
            self.assertEqual({p.parent for k, p in paths.items() if k != "nested"}, {paths["save"].parent})
            with self.assertRaises(FileExistsError):
                probe.make_inputs(root)

    def test_non_windows_fails_before_launch(self):
        with patch.object(probe.sys, "platform", "linux"), patch.object(probe.subprocess, "Popen") as child:
            with self.assertRaisesRegex(RuntimeError, "Windows"):
                probe.run(Path("missing.exe"))
            child.assert_not_called()

    def test_uia_actions_target_only_one_ordinary_owned_window(self):
        for stage in samples():
            script = probe.helper(stage)
            for guard in (
                "GetProcessById([int]$env:IRIS_UIA_PID)", "$player.SessionId -eq 0",
                "$player.MainWindowHandle -ne $handle", "$node.Current.ProcessId -ne $player.Id",
                "GetWindowThreadProcessId(hwnd, out owner)", "GetForegroundWindow() == hwnd",
                "$nodes.Count -gt 1", "Assert-IrisOwner $node", "Assert-IrisOwner $button",
                "$player.CloseMainWindow()", "$player.WaitForExit(7000)", "Find-IrisNode 'launch-mode'",
                "Get-ProfileDialog '设置'", "Get-IrisTab 'palette-apply'", "Get-IrisTab 'palette-cancel'",
                "Find-IrisNode 'palette-review'", "GetCurrentPattern($valuePattern).Current",
                "Test-IrisRetired 'apply'", "$v.Value, $v.Maximum", "Wait-Position 15",
            ):
                self.assertIn(guard, script)
            self.assertEqual(script.count("Get-ProfileDialog '核对本目录的片头片尾'"), 1)
            self.assertNotRegex(script, "RootElement|SendKeys|SetForegroundWindow|Invoke-Expression|"
                                        "Start-Process|Stop-Process|Get-Process|--dev-profile|--probe-profile")
            self.assertLess(len(subprocess.list2cmdline(["powershell", "-Command", script])), 31000)
        script = probe.helper("next")
        self.assertIn("Play-From 31.5 33.3 'crossing'", script)
        self.assertNotIn("Edit-Cuts '", script)
        with patch.object(probe.profile, "helper", return_value="unrecognized scenario"):
            with self.assertRaises(RuntimeError):
                probe.helper("save")
        with self.assertRaises(RuntimeError):
            probe.helper("foreign")

    def exercise(self, fault=None):
        self.started = []
        self.calls = []
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            program = root / "ordinary.exe"
            parent = root / "普通资料"
            marker = parent / "iris-next" / "profile.id"
            selected = ["--profile-dir", parent]
            env = probe.restart.environment("windows", root, {
                "SYSTEMROOT": "system", "APPDATA": "foreign", "IRIS_UIA_PID": "1000",
                "IRIS_PROFILE_DIR": "real", "MPV_HOME": "private", "IRIS_UIA_STAGE": "wrong",
            })
            for key in ("HOME", "TMP", "TEMP", "USERPROFILE", "LOCALAPPDATA", "APPDATA"):
                self.assertEqual(env[key], str(root))
            self.assertFalse({"IRIS_UIA_PID", "IRIS_PROFILE_DIR", "MPV_HOME", "IRIS_UIA_STAGE"} & env.keys())
            paths = [
                "剧集 A/第 1 集.y4m", "剧集 A/剧集 A/第 2 集.y4m", "剧集 A/第 2 集.y4m",
                "剧集 A/第 3 集.y4m", "剧集 A/第 4 集.y4m",
            ]
            traces = samples()

            def command(argv, **kw):
                self.assertEqual((kw["cwd"], kw["env"], kw["timeout"]), (root, env, 15))
                self.assertEqual(argv[0], program)
                self.assertIs(kw["stdin"], subprocess.DEVNULL)
                if not self.calls:
                    self.assertEqual(argv[1:], ["--probe-video"])
                    self.calls.append("binary")
                    reason = b"missing clip" if fault == "devtools" else b"usage: iris [--check-startup]"
                    return subprocess.CompletedProcess(argv, 1, b"", b"iris-next-dev: " + reason)
                if len(self.calls) == 1:
                    self.assertEqual(argv[1:], [*selected, "--init-profile"])
                    self.calls.append("init")
                    marker.parent.mkdir()
                    marker.write_bytes(b"iris-next-v1\n42\n")
                    response = b"" if fault == "empty init" else b"iris-next: profile initialized\n"
                else:
                    self.assertEqual(argv[1:], [*selected, "--verify-profile"])
                    self.assertEqual(self.started[-1].poll(), 0)
                    self.calls.append("verify")
                    response = b"busy" if fault == "lock" else b"iris-next: profile verified\n"
                return subprocess.CompletedProcess(argv, 0, response, b"")

            def launch(argv, **kw):
                index = len(self.started)
                self.assertEqual(argv, [program, *selected, "--", root / "media" / paths[index]])
                self.assertEqual((kw["cwd"], kw["env"]), (root, env))
                for name in ("stdin", "stdout", "stderr"):
                    self.assertIs(kw[name], subprocess.DEVNULL)
                proc = MagicMock(pid=108 + index, returncode=None)
                proc.poll.side_effect = lambda: proc.returncode

                def wait(timeout):
                    self.assertLessEqual(timeout, 8)
                    proc.returncode = 1 if fault == "exit" else 0
                    return proc.returncode

                proc.wait.side_effect = wait
                self.started.append(proc)
                return proc

            def read(argv, cwd, helper_env, timeout):
                index = len(self.started) - 1
                stage = list(traces)[index]
                pid = 108 + index
                self.assertEqual((cwd, timeout), (root, 60))
                self.assertEqual(helper_env, dict(env, IRIS_UIA_PID=str(pid), IRIS_UIA_STAGE=stage, IRIS_UIA_M2="1"))
                self.assertEqual(argv, [
                    Path("system/System32/WindowsPowerShell/v1.0/powershell.exe"),
                    "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", probe.helper(stage),
                ])
                self.calls.append(stage)
                if fault == "timeout":
                    raise RuntimeError("profile probe timed out")
                if fault == "replacement":
                    marker.write_bytes(b"iris-next-v1\n43\n")
                if fault == "media":
                    (root / "media" / paths[index]).write_bytes(b"replaced fixture")
                if fault == "session":
                    (root / "iris-next-dev-leftover").mkdir()
                return encode(traces[stage], 1000 if fault == "pid" else pid)

            with (
                patch.object(subprocess, "Popen", side_effect=launch),
                patch.object(subprocess, "run", side_effect=command),
                patch.object(probe.restart, "check_initialized") as init,
                patch.object(probe.profile, "_command", side_effect=read),
            ):
                reports = probe.Trial(program, root, env).exercise()
            init.assert_called_once_with(marker.parent)
            self.assertEqual(reports, {
                "save": "open=1.400/40s@1830ms",
                "nested": "open=1.300/52s@1690ms",
                "next": ("open=16.400/46s@2040ms manual-intro=5.600/46s@1330ms "
                         "manual-credits=37.700/46s@1440ms crossing=33.400/46s@2005ms end=46.000/46s@2670ms"),
                "erase": "open=15.700/44s@1630ms",
                "cleared": "open=1.100/48s@1350ms",
            })

    def test_five_independent_opens_verify_the_original_profile_between_episodes(self):
        self.exercise()
        self.assertEqual(self.calls, ["binary", "init", "save", "verify", "nested", "verify",
                                      "next", "verify", "erase", "verify", "cleared", "verify"])
        for player in self.started:
            player.kill.assert_not_called()
            self.assertEqual(player.poll(), 0)

    def test_bad_build_wrong_owner_timeout_and_ownership_changes_stop_immediately(self):
        for fault in ("devtools", "empty init", "pid", "timeout", "exit", "replacement", "media", "session", "lock"):
            with self.subTest(fault=fault):
                with self.assertRaises(RuntimeError):
                    self.exercise(fault)
                self.assertEqual(len(self.started), 0 if fault in ("devtools", "empty init") else 1)
                for player in self.started:
                    self.assertIsNotNone(player.poll())
                    self.assertEqual(player.kill.call_count, int(fault in ("pid", "timeout")))


if __name__ == "__main__":
    unittest.main()
