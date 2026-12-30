"""Verify resume points and time markers in the ordinary Windows player.

Requires an idle, visible desktop. Register only two generated silent Y4Ms via
the player-owned folder picker. All UI and read-only checks use a fresh
temporary profile. No user profile, clip, database edit or global keystroke.
"""
import argparse
from contextlib import closing
import os
from pathlib import Path
import re
import sqlite3
import struct
import subprocess
import sys
import tempfile

if __package__:
    from . import probe_folder_skip_uia as skips
    from . import probe_library_uia as library
else:
    import probe_folder_skip_uia as skips
    import probe_library_uia as library

restart = skips.restart
profile = skips.profile


def make_inputs(root):
    library.prepare_picker_home(root)
    media = root / "media"
    folder = media / "剧集 A"
    folder.mkdir(parents=True)
    anchor = media / "anchor.y4m"
    restart.write_clip(anchor)
    episodes = []
    for name, duration in (("A.y4m", 60), ("B.y4m", 50)):
        clip = folder / name
        # Distinct full-file digests and durations. All chosen timestamps
        # are exactly representable by this tenth-second video clock.
        with clip.open("xb") as stream:
            stream.write(b"YUV4MPEG2 W32 H16 F10:1 Ip A1:1 C420jpeg\n")
            for index in range(duration * 10):
                stream.write(b"FRAME\n" + bytes([duration + index % 150]) * 512 + bytes([128]) * 256)
        episodes.append(clip)
    return anchor, *episodes


def replace_once(text, old, new):
    if not old or text.count(old) != 1:
        raise RuntimeError("unrecognized Windows UIA helper")
    return text.replace(old, new)


def registration():
    # Preserve the complete native dialog, owner, foreground, drive, path,
    # readback and two-entry fixture checks. Change only the fixture names.
    script = library.helper("recover")
    for old, new in (
        (library.RECOVER, "\n    Add-Album\n    Test-Playback\n"),
        ("^iris-library-uia-", "^iris-resume-uia-"),
        ("'media', 'album'", "'media', '剧集 A'"),
        ("foreach ($leaf in 'A.png', 'B.png')", "foreach ($leaf in 'A.y4m', 'B.y4m')"),
        ("@('图片，A.png，缩略图已就绪', '图片，B.png，缩略图已就绪')", "@('影音，A.y4m', '影音，B.y4m')"),
    ):
        script = replace_once(script, old, new)
    return script


OPEN = r"""
    $privateMode = $env:IRIS_UIA_STAGE -ceq 'private'
    $playing = Get-IrisFocus 'transport' '暂停' $true
    # Never seek or pause before the automatic opening decision.
    if ($env:IRIS_UIA_STAGE -ceq 'resume') { Wait-Position 32.5 }
    elseif ($env:IRIS_UIA_STAGE -cin 'intro', 'sibling') { Wait-Position 15 }
    else { Wait-Position 1 }
    Invoke-IrisButton $playing
    $pause = Get-IrisFocus 'transport' '播放' $false
    if ($privateMode) { Test-IrisStatus 'launch-mode' '隐私窗口（实验）' }
    elseif (Find-IrisNode 'launch-mode') { throw 'unexpected launch mode' }
    $clock = Find-IrisNode 'position'
    $v = $clock.GetCurrentPattern($range).Current
    if ($clock.Current.ControlType -ne $types::Slider -or $clock.Current.Name -cne '播放进度' -or
        !$clock.Current.IsEnabled -or $v.IsReadOnly -or $v.Minimum -ne 0) { throw 'invalid clock' }
    $age = [long]([DateTime]::UtcNow - $player.StartTime.ToUniversalTime()).TotalMilliseconds
    Assert-IrisOwner $clock
    [Console]::WriteLine(([string]::Format([cultureinfo]::InvariantCulture,
        '{0} clock {1:F3}/{2} {3}', $player.Id, $v.Value, $v.Maximum, $age)))

    function Open-Markers {
        $start = Get-IrisFocus 'open-palette' '命令面板' $true
        Invoke-IrisButton $start
        return Get-ProfileDialog '命令面板'
    }

    function Close-Markers($page) {
        $back = Get-IrisFocus 'palette-back' '关闭' $true $page
        Invoke-IrisButton $back
        $null = Get-ProfileReturn
    }
"""


MARKERS = r"""
    function Invoke-Marker($command, $label, $at) {
        $page = Open-Markers
        $button = Get-ProfileResult $page $command ('palette-' + $command) $label
        Invoke-IrisButton $button
        $null = Get-ProfileReturn
        if ($command -ceq 'add_time_marker') {
            Test-IrisStatus 'media-status' '已在当前播放位置添加标记'
        } else {
            # Read only. No corrective seek may hide a broken marker command.
            Test-IrisRange 'position' $at $false
        }
    }
"""


ACTIONS = {
    "save": r"""
    Test-IrisRange 'position' 15.5 $true
    Edit-Cuts 'intro' 0 0 $false 15 0
    Test-IrisRange 'position' 8.5 $true
    Invoke-Marker 'add_time_marker' '在当前时间添加标记'
    Invoke-Marker 'add_time_marker' '在当前时间添加标记'
    Test-IrisRange 'position' 24.5 $true
    Invoke-Marker 'add_time_marker' '在当前时间添加标记'
    Test-IrisRange 'position' 32.5 $true
""",
    "private": r"""
    Test-IrisRange 'position' 45.5 $true
    $page = Open-Markers
    $field = Get-ProfileSearch $page
    Test-IrisText $field 'time_marker'
    Notice '没有匹配的命令' 'no-private-markers'
    Assert-IrisOwner $page
    $buttons = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Button)
    if ($page.FindAll($scope, $buttons).Count -ne 1 -or !(Find-IrisNode 'palette-back' $page)) {
        throw 'private marker action'
    }
    Close-Markers $page
    Test-IrisRange 'position' 45.5 $false
""",
    "resume": r"""
    Invoke-Marker 'prev_time_marker' '上一个时间标记' 24.5
    Invoke-Marker 'prev_time_marker' '上一个时间标记' 8.5
    Invoke-Marker 'next_time_marker' '下一个时间标记' 24.5
    Test-IrisRange 'position' 6.5 $true
""",
    "intro": r"""
    Invoke-Marker 'prev_time_marker' '上一个时间标记' 8.5
    Invoke-Marker 'next_time_marker' '下一个时间标记' 24.5
""",
    "sibling": r"""
    # A different registered clip has the folder rule and the ability to
    # add markers, but neither neighbor from A may be offered.
    $page = Open-Markers
    $null = Get-ProfileResult $page 'time_marker' 'palette-add_time_marker' '在当前时间添加标记'
    Close-Markers $page
""",
}


def fragment(text, start, stop):
    if text.count(start) != 1 or text.count(stop) != 1 or text.index(start) >= text.index(stop):
        raise RuntimeError("unrecognized Windows UIA fragment")
    return text[text.index(start):text.index(stop)]


def helper(stage):
    if stage == "register":
        return registration()
    if stage not in ACTIONS:
        raise RuntimeError("unknown resume scenario")
    # Reuse the tested owned-window harness and folder preview. The private
    # scenario has no Apply action or marker write function.
    start = "    if ($player.SessionId" if stage == "save" else "    function Wait-Position("
    functions = fragment(skips.COMMON, start, "    function Read-Clock(")
    if stage == "private":
        functions += fragment(library.OBSERVE, "    function Notice(", "    function Click-Control(")
    if stage in ("save", "resume", "intro"):
        functions += MARKERS
    source = skips.helper("save")
    return replace_once(source, skips.COMMON + skips.SCENARIOS["save"], functions + OPEN + ACTIONS[stage])


def validate(pid, stage, output):
    """Check every observed action in order. Process age bounds ordinary playback."""
    if type(pid) is not int or pid <= 0 or stage not in ("register", *ACTIONS):
        raise RuntimeError("invalid resume observation target")
    rows = iter(enumerate(output.splitlines(), 1))

    def expect(label):
        i, row = next(rows, (0, ""))
        if row != f"{pid} {label}":
            raise RuntimeError(f"{stage} unexpected UIA observation {i}")

    def button(key, label):
        expect(f"{key} ControlType.Button {label} focus=True")

    def seek(value, duration=60):
        expect(f"position ControlType.Slider 播放进度 0/{value}/{duration}")

    def search(term):
        expect("palette-search ControlType.Edit 搜索命令和设置 focus=True")
        expect("text " + term)

    def menu(term):
        button("open-palette", "命令面板")
        expect("dialog ControlType.Window 命令面板 background=hidden")
        search(term)

    def marker(direction, target=None):
        key = direction + "_time_marker"
        menu(key)
        button("palette-" + key, {"add": "在当前时间添加标记", "prev": "上一个时间标记",
                                  "next": "下一个时间标记"}[direction])
        button("open-palette", "命令面板")
        if target is None:
            expect("media-status ControlType.StatusBar 已在当前播放位置添加标记 observed")
        else:
            seek(target)

    button("transport", "暂停")
    button("transport", "播放")
    if stage == "register":
        seek(1.5, 10)
        button("gallery", "图库侧栏")
        expect("rows gallery-list 图库项目 focus=0 ids=gallery-option-1 names=当前目标，影音，anchor.y4m")
        expect("same paused clip")
        button("gallery-more", "更多")
        button("gallery-add", "添加目录到资料库")
        expect("folder owned verified")
        expect("rows gallery-list 图库项目 focus=0 ids=source-a|source-b names=影音，A.y4m|影音，B.y4m")
        expect("retired add rejected")
        expect("same paused clip")
        report = "two synthetic videos"
    else:
        if stage == "private":
            expect("launch-mode ControlType.StatusBar 隐私窗口（实验） observed")
        duration = 50 if stage == "sibling" else 60
        _, line = next(rows, (0, ""))
        sample = re.fullmatch(rf"{pid} clock ([0-9]{{1,2}}\.[0-9]{{3}})/{duration} ([1-9][0-9]{{0,4}})", line)
        if not sample:
            raise RuntimeError(f"{stage} missing opening clock")
        position, age = float(sample[1]), int(sample[2]) / 1000
        report = f"open={sample[1]}/{duration}s@{sample[2]}ms"
        if stage == "resume":
            valid = 32.5 <= position < 40 and age + 22 < position <= age + 33
        elif stage in ("intro", "sibling"):
            valid = 15 <= position < 22 and age + 9 < position <= age + 15.5
        else:
            valid = 1 <= position < 8 and position <= age + 0.5
        if not valid:
            raise RuntimeError(f"{stage} unexpected start or ambiguous timing ({report})")

    if stage == "save":
        seek(15.5)
        menu("open_settings")
        button("palette-open_settings", "打开设置…")
        expect("dialog ControlType.Window 设置 background=hidden")
        search("本目录")
        expect("folder-skip-intro ControlType.Button 本目录 · 跳过片头至当前位置（现为 0 秒） observed")
        expect("folder-skip-outro ControlType.Button 本目录 · 从当前位置跳过片尾（现为 0 秒） observed")
        expect("choices intro outro")
        button("folder-skip-intro", "本目录 · 跳过片头至当前位置（现为 0 秒）")
        expect("dialog ControlType.Window 核对本目录的片头片尾 background=hidden")
        expect("palette-review ControlType.Document 核对本目录的片头片尾 focus=True")
        expect("review 只应用于当前目录「剧集 A」中的视频，不含子目录。|片头　0 秒 → 15 秒|片尾倒数　0 秒 → 0 秒")
        button("palette-cancel", "取消")
        button("palette-apply", "确认应用")
        button("open-palette", "命令面板")
        expect("media-status ControlType.StatusBar 本目录的跳过规则已保存 observed")
        seek(8.5)
        marker("add")
        marker("add")
        seek(24.5)
        marker("add")
        seek(32.5)
    elif stage in ("private", "sibling"):
        if stage == "private":
            seek(45.5)
        menu("time_marker")
        if stage == "private":
            expect("status no-private-markers")
        else:
            button("palette-add_time_marker", "在当前时间添加标记")
        button("palette-back", "关闭")
        button("open-palette", "命令面板")
        if stage == "private":
            seek(45.5)
    elif stage in ("resume", "intro"):
        if stage == "resume":
            marker("prev", 24.5)
        marker("prev", 8.5)
        marker("next", 24.5)
        if stage == "resume":
            seek(6.5)
    expect("nodes removed")
    if next(rows, None) is not None:
        raise RuntimeError(f"{stage} unexpected additional UIA events")
    return report


def check_markers(payload, digest):
    # The palette navigates distinct timestamps only. Independently check that
    # the two clicks at 8.5 s actually left two separate IDs for this video.
    prefix = b"\x01" + digest.encode("ascii") + b"\x03\x00"
    if not isinstance(payload, bytes) or not payload.startswith(prefix):
        raise RuntimeError("marker count or media digest mismatch")
    data = payload[len(prefix):]
    ids = set()
    for expected in (8500, 8500, 24500):
        if len(data) < 10:
            raise RuntimeError("truncated time marker")
        time, length = struct.unpack_from("<QH", data)
        key = data[10:10 + length]
        if (time != expected or not re.fullmatch(rb"[a-zA-Z0-9_.-]{1,256}", key) or key in ids
                or data[10 + length:14 + length] != bytes(4)):
            raise RuntimeError("wrong marker time, identity, title or color")
        ids.add(key)
        data = data[14 + length:]
    if data:
        raise RuntimeError("extra time marker data")


def read_saved(folder, identity, digest, stage, prior=None):
    """Read the closed generated profile only, with no SQLite recovery or writes."""
    positions = {"save": 32, "resume": 6, "intro": 24, "sibling": 24}
    if stage not in positions or (prior is None) != (stage == "save"):
        raise RuntimeError("missing preceding ordinary playback")
    files = restart.snapshot(folder)
    if Path("library.sqlite3") not in files or any(
        Path("library.sqlite3" + suffix) in files for suffix in ("-wal", "-journal", "-shm")
    ):
        raise RuntimeError("incomplete closed profile")
    uri = (folder / "library.sqlite3").as_uri() + "?mode=ro&immutable=1"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        db.execute("PRAGMA trusted_schema=OFF")
        if db.execute("SELECT slot,profile FROM state").fetchmany(2) != [(1, identity)]:
            raise RuntimeError("wrong profile identity")
        marks = db.execute("SELECT key,revision,value FROM records WHERE collection=7").fetchmany(2)
        if len(marks) != 1:
            raise RuntimeError("missing or unrelated marker rows")
        key, marker_rev, payload = marks[0]
        if (not re.fullmatch(rf"markers/{identity}/[1-9][0-9]*/[1-9][0-9]*", key) or marker_rev < 1):
            raise RuntimeError("missing media identity")
        check_markers(payload, digest)
        position_key = "progress/" + key.removeprefix("markers/")
        progress = db.execute("SELECT revision,value FROM records WHERE collection=5 AND key=?",
                              (position_key,)).fetchmany(2)
    if len(progress) != 1 or len(progress[0][1]) != 153:
        raise RuntimeError("expected one unambiguous progress checkpoint")
    rev, raw = progress[0]
    version, seconds, nanos, duration, fraction, recorded = struct.unpack("<BQIQI128s", raw)
    if (version, seconds, nanos, duration, fraction) != (1, positions[stage], 500000000, 60, 0):
        raise RuntimeError(f"{stage} stored position or duration mismatch")
    # Each of the 1024 bits records real playback. All user seeks and marker
    # jumps happen while paused. No run can have traversed these gaps.
    start, end = {"save": (0, 8), "resume": (32, 40), "intro": (15, 22), "sibling": (0, 0)}[stage]
    allowed = (1 << ((end * 1024 + 59) // 60)) - (1 << (start * 1024 // 60))
    if prior is not None:
        allowed |= prior[2]
    watched = int.from_bytes(recorded, "little")
    if rev < 1 or not watched or watched & ~allowed:
        raise RuntimeError(f"{stage} missing playback or fabricated watched interval")
    current = marks[0], rev, watched
    if prior is not None:
        if (marks[0] != prior[0] or watched & prior[2] != prior[2]
                or (stage != "sibling" and rev <= prior[1]) or (stage == "sibling" and current != prior)):
            raise RuntimeError("restored markers or progress changed unexpectedly")
    return current


class Trial(skips.forward.Trial):
    def playback(self, parent, stage, clip):
        flags = ["--private-window"] if stage == "private" else ["--profile-dir", parent]
        shell = Path(self.env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        command = [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", helper(stage)]
        if len(subprocess.list2cmdline(command).encode("utf-16-le")) >= 65534:
            raise RuntimeError("Windows UIA command exceeds the Windows limit")
        with self.window(*flags, "--", clip) as player:
            if player.poll() is not None:
                raise RuntimeError(f"{stage} player exited before UIA")
            env = dict(self.env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_M2="1", IRIS_UIA_STAGE=stage)
            try:
                output = profile._command(command, self.root, env, 60)
            except RuntimeError as error:
                raise RuntimeError(f"{stage} UIA failed ({error})") from None
            return validate(player.pid, stage, output)

    def exercise(self):
        if b"usage: iris " not in self.run("--probe-video", rejected=True):
            raise RuntimeError("an ordinary build without devtools is required")
        anchor, first, second = make_inputs(self.root)
        media = restart.snapshot(anchor.parent)
        digest = media[first.relative_to(anchor.parent)][3].hex()
        parent = self.root / "普通资料"
        parent.mkdir()
        if self.run("--profile-dir", parent, "--init-profile") != b"iris-next: profile initialized\n":
            raise RuntimeError("profile initialization not confirmed")
        selected = parent / "iris-next"
        identity = int(restart.check_initialized(selected).splitlines()[1])
        marker = Path("iris-next/profile.id")
        token = restart.snapshot(parent)[marker]
        reports, saved = {}, None
        for stage, clip in (("register", anchor), ("save", first), ("private", first),
                            ("resume", first), ("intro", first), ("sibling", second)):
            before = restart.snapshot(parent) if stage == "private" else None
            reports[stage] = self.playback(parent, stage, clip)
            closed = restart.snapshot(parent)
            if before is not None and closed != before:
                raise RuntimeError("private playback changed the ordinary profile")
            if (closed.get(marker) != token or restart.snapshot(anchor.parent) != media
                    or any(self.root.glob("iris-next-dev-*"))):
                raise RuntimeError(f"{stage} ownership or generated media changed")
            if stage not in ("register", "private"):
                saved = read_saved(selected, identity, digest, stage, saved)
            if self.run("--profile-dir", parent, "--verify-profile") != b"iris-next: profile verified\n":
                raise RuntimeError(f"{stage} did not release its profile")
        return reports


def run(binary):
    if sys.platform != "win32":
        raise RuntimeError("resume UIA requires an idle visible Windows desktop")
    binary = binary.resolve(strict=True)
    if not binary.is_file() or binary.suffix.lower() != ".exe":
        raise RuntimeError("expected an ordinary Iris executable")
    with tempfile.TemporaryDirectory(prefix="iris-resume-uia-") as temp:
        root = Path(temp).resolve(strict=True)
        env = restart.environment("windows", root, os.environ)
        if not env.get("SYSTEMROOT") or not re.fullmatch("[a-zA-Z]:", root.drive):
            raise RuntimeError("a local Windows temporary folder and system directory are required")
        reports = Trial(binary, root, env).exercise()
    for stage, sample in reports.items():
        print(f"{stage} {sample}")
    print("Verified ordinary resume (32.5s), rewatch (6.5s), intro (15s), three markers and private isolation")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ordinary-bin", type=Path, required=True, help="Iris Next built without devtools")
    try:
        run(parser.parse_args().ordinary_bin)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError, sqlite3.Error) as error:
        sys.exit(f"Resume launch, check or cleanup failed ({type(error).__name__})")
