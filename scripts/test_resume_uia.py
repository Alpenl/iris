"""Offline failures for ordinary UIA resume, private opens and marker recovery."""
from contextlib import closing
import hashlib
from pathlib import Path
import sqlite3
import struct
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch

if __package__:
    from . import probe_resume_uia as probe
else:
    import probe_resume_uia as probe


def button(key, name):
    return f"{key} ControlType.Button {name} focus=True"


PAUSED = [button("transport", "暂停"), button("transport", "播放")]
START = button("open-palette", "命令面板")
SEARCH = "palette-search ControlType.Edit 搜索命令和设置 focus=True"
MENU = [START, "dialog ControlType.Window 命令面板 background=hidden", SEARCH]
BACK = [button("palette-back", "关闭"), START]
ADDER = button("palette-add_time_marker", "在当前时间添加标记")
SAVED = "media-status ControlType.StatusBar 已在当前播放位置添加标记 observed"
ADD = [*MENU, "text add_time_marker", ADDER, START, SAVED]
PREV = [*MENU, "text prev_time_marker", button("palette-prev_time_marker", "上一个时间标记"), START]
NEXT = [*MENU, "text next_time_marker", button("palette-next_time_marker", "下一个时间标记"), START]


def position(value, total=60):
    return f"position ControlType.Slider 播放进度 0/{value}/{total}"


def samples():
    register = [
        position(1.5, 10), button("gallery", "图库侧栏"),
        "rows gallery-list 图库项目 focus=0 ids=gallery-option-1 names=当前目标，影音，anchor.y4m",
        "same paused clip", button("gallery-more", "更多"),
        button("gallery-add", "添加目录到资料库"), "folder owned verified",
        "rows gallery-list 图库项目 focus=0 ids=source-a|source-b names=影音，A.y4m|影音，B.y4m",
        "retired add rejected", "same paused clip",
    ]
    save = [
        "clock 1.300/60 1770", position(15.5), *MENU, "text open_settings",
        button("palette-open_settings", "打开设置…"),
        "dialog ControlType.Window 设置 background=hidden", SEARCH, "text 本目录",
        "folder-skip-intro ControlType.Button 本目录 · 跳过片头至当前位置（现为 0 秒） observed",
        "folder-skip-outro ControlType.Button 本目录 · 从当前位置跳过片尾（现为 0 秒） observed",
        "choices intro outro", button("folder-skip-intro", "本目录 · 跳过片头至当前位置（现为 0 秒）"),
        "dialog ControlType.Window 核对本目录的片头片尾 background=hidden",
        "palette-review ControlType.Document 核对本目录的片头片尾 focus=True",
        "review 只应用于当前目录「剧集 A」中的视频，不含子目录。|片头　0 秒 → 15 秒|片尾倒数　0 秒 → 0 秒",
        button("palette-cancel", "取消"), button("palette-apply", "确认应用"), START,
        "media-status ControlType.StatusBar 本目录的跳过规则已保存 observed",
        position(8.5), *ADD, *ADD, position(24.5), *ADD, position(32.5),
    ]
    private = [
        "launch-mode ControlType.StatusBar 隐私窗口（实验） observed",
        "clock 1.400/60 1900", position(45.5), *MENU, "text time_marker",
        "status no-private-markers", *BACK, position(45.5),
    ]
    navigation = [*PREV, position(8.5), *NEXT, position(24.5)]
    resume = ["clock 33.500/60 1620", *PREV, position(24.5), *navigation, position(6.5)]
    intro = ["clock 16.200/60 1690", *navigation]
    sibling = ["clock 15.600/50 1500", *MENU, "text time_marker", ADDER, *BACK]
    return {stage: [*PAUSED, *rows, "nodes removed"] for stage, rows in
            (("register", register), ("save", save), ("private", private), ("resume", resume),
             ("intro", intro), ("sibling", sibling))}


def report(rows, pid=57):
    return "".join(f"{pid} {row}\n" for row in rows)


def markers(digest="a" * 64, ids=(b"one", b"two", b"three"), times=(8500, 8500, 24500)):
    blob = b"\x01" + digest.encode("ascii") + b"\x03\x00"
    for value, key in zip(times, ids, strict=True):
        blob += struct.pack("<QH", value, len(key)) + key + b"\x00" * 4
    return blob


def checkpoint(position=32, bits=255):
    return struct.pack("<BQIQI", 1, position, 500000000, 60, 0) + bits.to_bytes(128, "little")


def fixture(folder, mark=None, progress=None):
    folder.mkdir()
    db = sqlite3.connect(folder / "library.sqlite3")
    try:
        db.executescript("""
            CREATE TABLE state(slot INTEGER,profile INTEGER,revision INTEGER);
            INSERT INTO state VALUES(1,12,20);
            CREATE TABLE records(collection INTEGER,key TEXT,revision INTEGER,value BLOB);
        """)
        db.executemany("INSERT INTO records VALUES (?,?,?,?)", [
            (7, "markers/12/8/1", 5, markers() if mark is None else mark),
            (5, "progress/12/8/1", 6, checkpoint() if progress is None else progress),
        ])
        db.commit()
    finally:
        db.close()


class ResumeTests(unittest.TestCase):
    def test_exact_order_and_owner_for_every_operation(self):
        for stage, rows in samples().items():
            with self.subTest(stage=stage):
                probe.validate(57, stage, report(rows))
            for n in range(len(rows)):
                for change in ([], [rows[n]] * 2, [rows[n] + " stale"]):
                    with self.subTest(stage=stage, n=n), self.assertRaises(RuntimeError):
                        probe.validate(57, stage, report(rows[:n] + change + rows[n + 1:]))
            for invalid in ("", report(rows, 58), report(rows) + "57 extra\n"):
                with self.assertRaises(RuntimeError):
                    probe.validate(57, stage, invalid)

    def test_natural_playback_and_wrong_resume_authority_cannot_match(self):
        for stage, old, bad in [
            ("register", "影音，B.y4m", "影音，A.y4m"),
            ("save", "0 秒 → 15 秒", "0 秒 → 16 秒"),
            ("save", "1.300/60", "15.300/60"),
            ("private", "1.400/60", "32.500/60"),
            ("private", "1.400/60", "15.000/60"),
            ("private", "status no-private-markers", ADDER),
            ("resume", "33.500/60 1620", "33.500/60 33600"),
            ("resume", "33.500/60", "16.400/60"),
            ("resume", "33.500/60", "45.500/60"),
            ("resume", "33.500/60", "32.400/60"),
            ("resume", "33.500/60", "NaN/60"),
            ("resume", "0/24.5/60", "0/8.5/60"),
            ("resume", "0/8.5/60", "0/15/60"),
            ("intro", "16.200/60", "6.500/60"),
            ("intro", "16.200/60", "32.500/60"),
            ("intro", "16.200/60 1690", "16.200/60 9950"),
            ("sibling", "15.600/50", "15.600/60"),
            ("sibling", "15.600/50", "24.500/50"),
            ("sibling", "palette-add_time_marker", "palette-prev_time_marker"),
        ]:
            with self.subTest(stage=stage, edit=bad):
                text = report(samples()[stage])
                self.assertIn(old, text)
                with self.assertRaises(RuntimeError):
                    probe.validate(57, stage, text.replace(old, bad, 1))

    def test_two_same_time_marks_need_independent_ids_and_the_video_digest(self):
        with tempfile.TemporaryDirectory() as root:
            for i, mark in enumerate([
                markers("b" * 64), markers(ids=(b"one", b"one", b"two")), markers(ids=(b"", b"b", b"c")),
                markers(ids=(b"bad id", b"b", b"c")), markers(ids=(b"a" * 257, b"b", b"c")),
                markers(times=(8500, 8501, 24500)), markers()[:-1], markers() + b"x", b"",
            ]):
                path = Path(root) / str(i)
                fixture(path, mark)
                with self.subTest(sample=i), self.assertRaises(RuntimeError):
                    probe.read_saved(path, 12, "a" * 64, "save")

    def test_immutable_reader_distinguishes_rewatch_missing_history_and_fabricated_footprints(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "synthetic"
            fixture(path)
            before = probe.restart.snapshot(path)
            first = probe.read_saved(path, 12, "a" * 64, "save")
            self.assertEqual(probe.restart.snapshot(path), before)
            with self.assertRaises(RuntimeError):
                probe.read_saved(path, 12, "a" * 64, "resume", first)
            with self.assertRaises(RuntimeError):
                probe.read_saved(path, 13, "a" * 64, "save")
            for i, progress in enumerate([checkpoint(6), checkpoint(32, 0), checkpoint(32, 1 << 200),
                                          checkpoint(32, 255 | 1 << 510), checkpoint()[:-1],
                                          checkpoint() + checkpoint()[1:], b""]):
                folder = Path(root) / str(i)
                fixture(folder, progress=progress)
                with self.subTest(sample=i), self.assertRaises(RuntimeError):
                    probe.read_saved(folder, 12, "a" * 64, "save")

    def test_each_stage_keeps_owned_windows_picker_scope_and_read_only_marker_jumps(self):
        for stage in samples():
            script = probe.helper(stage)
            for guard in ("GetProcessById([int]$env:IRIS_UIA_PID)", "owner == pid && GetForegroundWindow() == hwnd",
                          "$player.MainWindowHandle -ne $handle", "$node.Current.ProcessId -ne $player.Id",
                          "$player.CloseMainWindow()", "$player.WaitForExit(7000)", "$nodes.Count -gt 1"):
                self.assertIn(guard, script)
            self.assertLess(len(subprocess.list2cmdline(["powershell", "-Mta", "-Command", script])), 31000)
            self.assertNotRegex(script, "RootElement|SendKeys|SetForegroundWindow|Invoke-Expression|"
                                        "Start-Process|Stop-Process|Get-Process|--dev-profile|--probe-profile")
            if stage == "register":
                for guard in ("^iris-resume-uia-", "IsWindowEnabled(main)", "GetWindow(popup, 4) == main",
                              "[IrisProbe.Window]::Picker($handle, $player.Id)", "ReparsePoint",
                              "GetFileSystemEntries($album).Length -ne 2", "'media', '剧集 A'",
                              "foreach ($leaf in 'A.y4m', 'B.y4m')", "'将此文件夹的媒体加入资料库'",
                              'Control(child, 1, "Button")', 'Control(child, 1152, "Edit")',
                              "GetLastActivePopup(main) == popup", "Ours(child, pid) && IsChild(popup, child)",
                              "IsWindowVisible(child) && IsWindowEnabled(child)", "!EqualsText(ok, prompt)",
                              "data.focus == edit", "EqualsText(edit, path)", "ok != button || field != edit",
                              "Assert-Picker 'write'", "$picker.Matches($album)", "Assert-Picker 'invoke'"):
                    self.assertIn(guard, script)
                self.assertEqual(script.count("$picker.Write($album)"), 1)
                self.assertEqual(script.count("$picker.Accept($album)"), 1)
                self.assertEqual(script.count("SendMessageTimeoutW(button, 0x00F5"), 1)
                self.assertLess(script.index("$picker.Matches($album)"), script.index("$picker.Accept($album)"))
            else:
                self.assertNotIn("function Add-Album", script)
            if stage in ("resume", "intro"):
                self.assertIn("Test-IrisRange 'position' $at $false", script)
                self.assertNotIn("Test-IrisRange 'position' $at $true", script)
                self.assertNotIn("Invoke-Marker 'add_time_marker'", script)
            if stage == "private":
                self.assertIn("Test-IrisStatus 'launch-mode' '隐私窗口（实验）'", script)
                self.assertIn("Notice '没有匹配的命令' 'no-private-markers'", script)
                self.assertNotIn("Invoke-Marker", script)
                self.assertNotIn("Edit-Cuts", script)
        with patch.object(probe.library, "helper", return_value="different dialog"):
            with self.assertRaises(RuntimeError):
                probe.helper("register")
        with patch.object(probe.skips, "helper", return_value="moved pause"):
            with self.assertRaises(RuntimeError):
                probe.helper("save")

    def test_only_distinct_generated_episodes_can_be_enrolled(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            anchor, one, two = probe.make_inputs(root)
            for leaf in ("Desktop", "Documents"):
                self.assertEqual(list((root / leaf).iterdir()), [])
            self.assertEqual(anchor, root / "media" / "anchor.y4m")
            self.assertEqual({p.name for p in one.parent.iterdir()}, {"A.y4m", "B.y4m"})
            self.assertEqual(one.parent, root / "media" / "剧集 A")
            self.assertEqual(two.parent, one.parent)
            for path, duration in ((anchor, 10), (one, 60), (two, 50)):
                header, body = path.read_bytes().split(b"\n", 1)
                self.assertIn(b" F10:1 ", header)
                self.assertEqual(body.count(b"FRAME\n"), duration * 10)
            before = probe.restart.snapshot(root)
            with self.assertRaises(FileExistsError):
                probe.make_inputs(root)
            self.assertEqual(probe.restart.snapshot(root), before)
        with patch.object(probe.sys, "platform", "linux"), patch.object(subprocess, "Popen") as process:
            with self.assertRaisesRegex(RuntimeError, "Windows"):
                probe.run(Path("missing.exe"))
            process.assert_not_called()

    def test_wrong_media_revision_extra_marker_and_leftover_journal_fail_closed(self):
        with tempfile.TemporaryDirectory() as temp:
            for n, sql in enumerate((
                "UPDATE records SET key='progress/12/8/2' WHERE collection=5",
                "UPDATE records SET key='markers/22/8/1' WHERE collection=7",
                "INSERT INTO records SELECT * FROM records WHERE collection=7",
                "UPDATE records SET revision=0 WHERE collection=7",
                "DELETE FROM records WHERE collection=7",
                None,
            )):
                folder = Path(temp) / str(n)
                fixture(folder)
                if sql:
                    with closing(sqlite3.connect(folder / "library.sqlite3")) as db, db:
                        db.execute(sql)
                else:
                    (folder / "library.sqlite3-journal").touch()
                before = probe.restart.snapshot(folder)
                with self.subTest(change=sql), self.assertRaises(RuntimeError):
                    probe.read_saved(folder, 12, "a" * 64, "save")
                self.assertEqual(probe.restart.snapshot(folder), before)

    def trial(self, fault=None):
        self.players, self.events = [], []
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            parent = root / "普通资料"
            selected = parent / "iris-next"
            database = selected / "library.sqlite3"
            binary = root / "ordinary.exe"
            base = ["--profile-dir", parent]
            env = probe.restart.environment("windows", root, {
                "SYSTEMROOT": "system", "APPDATA": "outside", "IRIS_UIA_PID": "foreign",
                "IRIS_UIA_STAGE": "other", "IRIS_PROFILE_DIR": "unrelated", "MPV_HOME": "outside",
            })
            self.assertFalse(set(env) & {"IRIS_PROFILE_DIR", "MPV_HOME", "IRIS_UIA_PID", "IRIS_UIA_STAGE"})
            for key in ("HOME", "TEMP", "USERPROFILE", "LOCALAPPDATA", "APPDATA"):
                self.assertEqual(env[key], str(root))
            first = root / "media" / "剧集 A" / "A.y4m"
            clips = [root / "media" / "anchor.y4m", first, first, first, first, first.with_name("B.y4m")]
            traces = samples()

            def command(argv, **kwargs):
                self.assertEqual((kwargs["cwd"], kwargs["env"], kwargs["timeout"]), (root, env, 15))
                self.assertEqual(argv[0], binary)
                if not self.events:
                    self.assertEqual(argv[1:], ["--probe-video"])
                    reason = b"missing clip" if fault == "devtools" else b"usage: iris [--check-startup]"
                    self.events.append("binary")
                    return subprocess.CompletedProcess(argv, 1, b"", b"iris-next-dev: " + reason)
                if len(self.events) == 1:
                    self.assertEqual(argv[1:], [*base, "--init-profile"])
                    self.events.append("init")
                    selected.mkdir(mode=0o700)
                    (selected / "profile.id").write_bytes(b"iris-next-v1\n12\n")
                    (selected / "profile.lock").touch()
                    (selected / "library.writer").touch()
                    with closing(sqlite3.connect(database)) as db, db:
                        db.executescript("""
                            PRAGMA application_id=0x49524953;
                            CREATE TABLE state(slot INTEGER,profile INTEGER,revision INTEGER);
                            INSERT INTO state VALUES(1,12,0);
                            CREATE TABLE records(collection INTEGER,key TEXT,revision INTEGER,value BLOB);
                            CREATE TABLE changes(slot INTEGER);
                        """)
                    result = b"iris-next: profile initialized\n" if fault != "init" else b""
                else:
                    self.assertEqual(argv[1:], [*base, "--verify-profile"])
                    self.assertEqual(self.players[-1].poll(), 0)
                    self.events.append("verify")
                    result = b"iris-next: profile verified\n" if fault != "lease" else b"busy"
                return subprocess.CompletedProcess(argv, 0, result, b"")

            def spawn(argv, **kwargs):
                index = len(self.players)
                flags = ["--private-window"] if index == 2 else base
                self.assertEqual(argv, [binary, *flags, "--", clips[index]])
                self.assertEqual((kwargs["cwd"], kwargs["env"]), (root, env))
                for stream in ("stdin", "stdout", "stderr"):
                    self.assertIs(kwargs[stream], subprocess.DEVNULL)
                player = MagicMock(pid=221 + index, returncode=None)
                player.poll.side_effect = lambda: player.returncode

                def wait(timeout):
                    self.assertLessEqual(timeout, 8)
                    player.returncode = 1 if fault == "exit" else 0
                    return player.returncode

                player.wait.side_effect = wait
                self.players.append(player)
                return player

            def window(argv, cwd, helper_env, timeout):
                stage = list(traces)[len(self.players) - 1]
                pid = self.players[-1].pid
                self.assertEqual((cwd, timeout), (root, 60))
                self.assertEqual(helper_env, dict(env, IRIS_UIA_PID=str(pid), IRIS_UIA_STAGE=stage, IRIS_UIA_M2="1"))
                self.assertEqual(argv, [
                    Path("system/System32/WindowsPowerShell/v1.0/powershell.exe"),
                    "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", probe.helper(stage),
                ])
                self.events.append(stage)
                if fault == "timeout":
                    raise RuntimeError("UIA timeout")
                if fault == "media":
                    first.write_bytes(b"replaced")
                if fault == "identity":
                    (selected / "profile.id").write_bytes(b"iris-next-v1\n987\n")
                if fault == "session":
                    (root / "iris-next-dev-remainder").mkdir()
                if stage == "private" and fault == "private-write":
                    (selected / "settings.toml").write_bytes(b"unexpected write")
                if stage in ("save", "resume", "intro", "sibling"):
                    digest = hashlib.sha256(first.read_bytes()).hexdigest()
                    with closing(sqlite3.connect(database)) as db, db:
                        if stage == "save":
                            db.executemany("INSERT INTO records VALUES (?,?,?,?)", [
                                (7, "markers/12/8/1", 5, markers(digest)),
                                (5, "progress/12/8/1", 6, checkpoint()),
                            ])
                        if stage == "resume":
                            bits = 1 << 560 if fault == "lost-interval" else 255 | 1 << 560
                            if fault == "seek-counted":
                                bits |= 1 << 110
                            db.execute("UPDATE records SET value=?,revision=8 WHERE collection=5", (checkpoint(6, bits),))
                            if fault == "changed-mark":
                                db.execute("UPDATE records SET revision=9 WHERE collection=7")
                        if stage == "intro":
                            db.execute("UPDATE records SET value=?,revision=10 WHERE collection=5",
                                       (checkpoint(24, 255 | 1 << 560 | 1 << 265),))
                        if stage == "sibling" and fault == "wrong-file":
                            db.execute("UPDATE records SET revision=11 WHERE collection=5")
                return report(traces[stage], 911 if fault == "pid" else pid)

            with (
                patch.object(subprocess, "run", side_effect=command),
                patch.object(subprocess, "Popen", side_effect=spawn),
                patch.object(probe.profile, "_command", side_effect=window),
            ):
                return probe.Trial(binary, root, env).exercise()

    def test_closed_profiles_and_private_authority_are_checked_between_processes(self):
        outputs = self.trial()
        self.assertEqual(list(outputs), list(samples()))
        self.assertEqual(outputs["resume"], "open=33.500/60s@1620ms")
        self.assertEqual(outputs["intro"], "open=16.200/60s@1690ms")
        self.assertEqual(self.events, ["binary", "init", "register", "verify", "save", "verify", "private",
                                      "verify", "resume", "verify", "intro", "verify", "sibling", "verify"])
        for player in self.players:
            player.kill.assert_not_called()

    def test_driver_rejects_first_failure_and_never_replays_a_gesture(self):
        for fault, count in [
            ("devtools", 0), ("init", 0), ("exit", 1), ("timeout", 1), ("pid", 1), ("lease", 1),
            ("media", 1), ("identity", 1), ("session", 1), ("private-write", 3),
            ("lost-interval", 4), ("seek-counted", 4), ("changed-mark", 4), ("wrong-file", 6),
        ]:
            with self.subTest(fault=fault):
                with self.assertRaises(RuntimeError):
                    self.trial(fault)
                self.assertEqual(len(self.players), count)
                for player in self.players:
                    self.assertIsNotNone(player.poll())
                    self.assertEqual(player.kill.call_count, int(fault in ("timeout", "pid")))


if __name__ == "__main__":
    unittest.main()
