"""Exercise the ordinary player's folder skips on an idle, visible Windows desktop.

Only synthetic, silent Y4M episodes and a new, explicitly selected temporary
profile are opened. UIA measures the player clock, not the composed pixels.
"""
import argparse
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

if __package__:
    from . import probe_forward_uia as forward
    from . import probe_profile_restart as restart
    from . import probe_profile_uia as profile
else:
    import probe_forward_uia as forward
    import probe_profile_restart as restart
    import probe_profile_uia as profile


def make_inputs(root):
    # Use the same basename for both the folder and file in the negative
    # control. Different durations also guard against reopening the last clip.
    folder = root / "media" / "剧集 A"
    child = folder / folder.name
    child.mkdir(parents=True)
    paths = {}
    for i, (stage, parent, name, seconds) in enumerate((
        ("save", folder, "第 1 集", 40),
        ("nested", child, "第 2 集", 52),
        ("next", folder, "第 2 集", 46),
        ("erase", folder, "第 3 集", 44),
        ("cleared", folder, "第 4 集", 48),
    )):
        path = parent / (name + ".y4m")
        with path.open("xb") as stream:
            # Tenth-second frames keep half-second seeks exact, and give the
            # credits clock adjacent timestamps during uninterrupted playback.
            stream.write(b"YUV4MPEG2 W32 H16 F10:1 Ip A1:1 C420jpeg\n")
            for frame in range(10 * seconds):
                stream.write(b"FRAME\n" + bytes([28 + i + frame % 180]) * 512 + bytes([128]) * 256)
        paths[stage] = path
    return paths


COMMON = r"""
    if ($player.SessionId -eq 0) { throw 'interactive desktop required' }
    $privateMode = $false
    $valuePattern = [System.Windows.Automation.ValuePattern]::Pattern
    $buttons = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Button)

    function Read-Cuts($page, $intro, $credits, $undo) {
        $keys = @('intro', 'outro')
        if ($intro) { $keys += 'clear-intro' }
        if ($credits) { $keys += 'clear-outro' }
        if ($intro -and $credits) { $keys += 'clear' }
        if ($undo) { $keys += 'undo' }
        $null = Wait-Iris 'folder-choices' {
            Assert-IrisOwner $page
            $page.FindAll($scope, $buttons).Count -eq (1 + $keys.Count) -and
                (Find-IrisNode 'palette-back' $page) -and (Find-IrisNode 'folder-skip-intro' $page)
        }
        $actual = foreach ($key in $keys) {
            $node = Find-IrisNode ('folder-skip-' + $key) $page
            if (!$node -or $node.Current.ControlType -ne $types::Button -or
                !$node.Current.IsKeyboardFocusable -or !$node.Current.IsEnabled) { throw 'bad cut row' }
            if ($key -cin 'intro', 'outro') { Write-IrisNode $node 'observed' }
            $node.Current.AutomationId.Substring('folder-skip-'.Length)
        }
        [Console]::WriteLine(('{0} choices {1}' -f $player.Id, ($actual -join ' ')))
    }

    function Open-Cuts($intro, $credits, $undo) {
        $start = Get-IrisFocus 'open-palette' '命令面板' $true
        Invoke-IrisButton $start
        $commands = Get-ProfileDialog '命令面板'
        $settings = Get-ProfileResult $commands 'open_settings' 'palette-open_settings' '打开设置…'
        Invoke-IrisButton $settings
        $page = Get-ProfileDialog '设置'
        $field = Get-ProfileSearch $page
        Test-IrisText $field '本目录'
        Read-Cuts $page $intro $credits $undo
        return $page
    }

    function Close-Cuts($page) {
        $back = Get-IrisFocus 'palette-back' '返回' $true $page
        Invoke-IrisButton $back
        $commands = Get-ProfileDialog '命令面板'
        $close = Get-IrisFocus 'palette-back' '关闭' $true $commands
        Invoke-IrisButton $close
        $null = Get-ProfileReturn
    }

    function Edit-Cuts($key, $intro, $credits, $undo, $newIntro, $newCredits, $cancel = $false) {
        $page = Open-Cuts $intro $credits $undo
        $id = 'folder-skip-' + $key
        $label = switch ($key) {
            'intro' { "本目录 · 跳过片头至当前位置（现为 $intro 秒）" }
            'outro' { "本目录 · 从当前位置跳过片尾（现为 $credits 秒）" }
            'clear' { '本目录 · 清除片头片尾规则' }
            'undo'  { '本目录 · 撤销上一次跳过规则更改' }
            default { throw 'unexpected action' }
        }
        $row = Get-IrisFocus $id $label $true $page
        Invoke-IrisButton $row
        $review = Get-ProfileDialog '核对本目录的片头片尾'
        $item = Wait-Iris 'review-document' {
            $doc = Find-IrisNode 'palette-review' $review
            if ($doc -and $doc.Current.HasKeyboardFocus) { $doc }
        }
        if ($item.Current.ControlType -ne $types::Document -or !$item.Current.IsKeyboardFocusable -or
            $item.Current.Name -cne '核对本目录的片头片尾' -or (Find-IrisNode 'palette-search')) {
            throw 'wrong review'
        }
        $text = $item.GetCurrentPattern($valuePattern).Current
        $lines = $text.Value -split '\r?\n'
        if (!$text.IsReadOnly -or $lines.Count -ne 5 -or
            $lines[0] -cne '只应用于当前目录「剧集 A」中的视频，不含子目录。' -or
            $lines[1] -cne "片头　$intro 秒 → $newIntro 秒" -or
            $lines[2] -cne "片尾倒数　$credits 秒 → $newCredits 秒" -or
            $lines[3] -or !$lines[4].Contains('片头从下次打开起生效，片尾仅在连续播放经过切点时跳过。')) {
            throw 'incorrect skip preview'
        }
        Write-IrisNode $item ('focus=' + $item.Current.HasKeyboardFocus)
        [Console]::WriteLine(('{0} review {1}' -f $player.Id, ($lines[0..2] -join '|')))
        $script:focused = $item
        $dismiss = Get-IrisTab 'palette-cancel' '取消'
        if ($cancel) {
            $old = (Find-IrisNode 'palette-apply' $review).GetCurrentPattern($invoke)
            Invoke-IrisButton $dismiss
            $page = Get-ProfileDialog '设置'
            $null = Get-IrisFocus $id $label $false $page
            Test-IrisRetired 'apply' { $old.Invoke() }
            Read-Cuts $page $intro $credits $undo
            Close-Cuts $page
        } else {
            $apply = Get-IrisTab 'palette-apply' '确认应用'
            Invoke-IrisButton $apply
            $null = Get-ProfileReturn
            Test-IrisStatus 'media-status' '本目录的跳过规则已保存'
        }
    }

    function Wait-Position($target) {
        $null = Wait-Iris 'playing' {
            $bar = Find-IrisNode 'position'
            $bar -and $bar.GetCurrentPattern($range).Current.Value -ge $target
        }
    }

    function Read-Clock($name, $watch) {
        $bar = Find-IrisNode 'position'
        if ($bar.Current.ControlType -ne $types::Slider -or $bar.Current.Name -cne '播放进度' -or
            !$bar.Current.IsEnabled -or (Find-IrisNode 'launch-mode')) { throw 'wrong player' }
        $v = $bar.GetCurrentPattern($range).Current
        if ($v.IsReadOnly -or $v.Minimum -ne 0) { throw 'invalid clock' }
        $ms = if ($watch) { $watch.ElapsedMilliseconds }
              else { [long]([DateTime]::UtcNow - $player.StartTime.ToUniversalTime()).TotalMilliseconds }
        Assert-IrisOwner $bar
        [Console]::WriteLine(([string]::Format([cultureinfo]::InvariantCulture,
            '{0} clock {1} {2:F3}/{3} {4}', $player.Id, $name, $v.Value, $v.Maximum, $ms)))
    }

    function Play-From($target, $until, $phase) {
        Test-IrisRange 'position' $target $true
        $start = Get-IrisFocus 'transport' '播放' $true
        $watch = [Diagnostics.Stopwatch]::StartNew()
        Invoke-IrisButton $start
        $playing = Get-IrisFocus 'transport' '暂停' $false
        Wait-Position $until
        if ($phase -ceq 'crossing') {
            # No input after this point. A jump past the boundary by hand
            # would not be evidence of automatic credits handling.
            Read-Clock $phase $watch
            $script:pause = Get-IrisFocus 'transport' '重新播放' $false
            Read-Clock 'end' $watch
        } else {
            Invoke-IrisButton $playing
            $script:pause = Get-IrisFocus 'transport' '播放' $false
            Read-Clock $phase $watch
        }
    }

    $playing = Get-IrisFocus 'transport' '暂停' $true
    # Wait before the first toggle. A premature pause would interrupt the
    # opening decision and could make an inherited cut look like a fresh open.
    if ($env:IRIS_UIA_STAGE -cin 'next', 'erase') { Wait-Position 15 }
    else { Wait-Position 1 }
    Invoke-IrisButton $playing
    $pause = Get-IrisFocus 'transport' '播放' $false
    Read-Clock 'open' $null
"""


SCENARIOS = {
    "save": r"""
    Test-IrisRange 'position' 15.5 $true
    Edit-Cuts 'intro' 0 0 $false 15 0 $true
    Edit-Cuts 'intro' 0 0 $false 15 0
    Test-IrisRange 'position' 27.5 $true
    Edit-Cuts 'outro' 15 0 $true 15 12
    Close-Cuts (Open-Cuts 15 12 $true)
""",
    "nested": "    Close-Cuts (Open-Cuts 0 0 $false)\n",
    "next": r"""
    Close-Cuts (Open-Cuts 15 12 $false)
    Play-From 4.5 5.5 'manual-intro'
    Play-From 36.5 37.5 'manual-credits'
    Play-From 31.5 33.3 'crossing'
""",
    "erase": r"""
    Edit-Cuts 'clear' 15 12 $false 0 0
    Edit-Cuts 'undo' 0 0 $true 15 12
    Edit-Cuts 'clear' 15 12 $false 0 0
    Close-Cuts (Open-Cuts 0 0 $true)
""",
    "cleared": "    Close-Cuts (Open-Cuts 0 0 $false)\n",
}


def helper(stage):
    # Retain the PID/HWND/foreground checks, single-shot UIA actions,
    # bounded waits and teardown. Never execute a development scenario.
    source = profile.helper()
    start, end = "    function Get-ProfileDialog", "    function Test-ProfileSettings"
    if (stage not in SCENARIOS or source.count(profile.PROFILE) != 1
            or profile.PROFILE.count(start) != 1 or profile.PROFILE.count(end) != 1):
        raise RuntimeError("unknown folder skip scenario or UIA helper")
    dialogs = start + profile.PROFILE.partition(start)[2].partition(end)[0]
    return source.replace(profile.PROFILE, dialogs + COMMON + SCENARIOS[stage])


def validate(pid, stage, output):
    """Judge raw UIA values independently of the helper's navigation checks."""
    durations = {"save": 40, "nested": 52, "next": 46, "erase": 44, "cleared": 48}
    if type(pid) is not int or pid <= 0 or stage not in durations:
        raise RuntimeError("invalid window or skip stage")
    total = durations[stage]
    rows = iter(enumerate(output.splitlines(), 1))
    clocks = []

    def expect(text):
        index, row = next(rows, (0, ""))
        if row != f"{pid} {text}":
            raise RuntimeError(f"{stage} unexpected UIA observation {index}")

    def clock(name):
        index, row = next(rows, (0, ""))
        sample = re.fullmatch(rf"{pid} clock {name} ([0-9]{{1,2}}\.[0-9]{{3}})/{total} ([1-9][0-9]{{0,4}})", row)
        if not sample:
            raise RuntimeError(f"{stage} missing {name} clock at {index}")
        clocks.append(f"{name}={sample[1]}/{total}s@{sample[2]}ms")
        return float(sample[1]), int(sample[2]) / 1000

    def button(key, name):
        expect(f"{key} ControlType.Button {name} focus=True")

    def transport(name):
        button("transport", name)

    def dialog(name):
        expect(f"dialog ControlType.Window {name} background=hidden")

    def search(query):
        expect("palette-search ControlType.Edit 搜索命令和设置 focus=True")
        expect(f"text {query}")

    def seek(value):
        expect(f"position ControlType.Slider 播放进度 0/{value}/{total}")

    def labels(intro, credits):
        return (f"本目录 · 跳过片头至当前位置（现为 {intro} 秒）",
                f"本目录 · 从当前位置跳过片尾（现为 {credits} 秒）")

    def choices(intro, credits, undo):
        first, last = labels(intro, credits)
        expect(f"folder-skip-intro ControlType.Button {first} observed")
        expect(f"folder-skip-outro ControlType.Button {last} observed")
        keys = "choices intro outro"
        if intro:
            keys += " clear-intro"
        if credits:
            keys += " clear-outro"
        if intro and credits:
            keys += " clear"
        expect(keys + (" undo" if undo else ""))

    def settings(intro, credits, undo=False):
        button("open-palette", "命令面板")
        dialog("命令面板")
        search("open_settings")
        button("palette-open_settings", "打开设置…")
        dialog("设置")
        search("本目录")
        choices(intro, credits, undo)

    def close():
        button("palette-back", "返回")
        dialog("命令面板")
        button("palette-back", "关闭")
        button("open-palette", "命令面板")

    def edit(key, before, after, *, undo=False, cancel=False):
        settings(*before, undo)
        first, last = labels(*before)
        name = {"intro": first, "outro": last, "clear": "本目录 · 清除片头片尾规则",
                "undo": "本目录 · 撤销上一次跳过规则更改"}[key]
        button("folder-skip-" + key, name)
        dialog("核对本目录的片头片尾")
        expect("palette-review ControlType.Document 核对本目录的片头片尾 focus=True")
        expect("review 只应用于当前目录「剧集 A」中的视频，不含子目录。"
               f"|片头　{before[0]} 秒 → {after[0]} 秒|片尾倒数　{before[1]} 秒 → {after[1]} 秒")
        button("palette-cancel", "取消")
        if cancel:
            dialog("设置")
            button("folder-skip-" + key, name)
            expect("retired apply rejected")
            choices(*before, undo)
            close()
        else:
            button("palette-apply", "确认应用")
            button("open-palette", "命令面板")
            expect("media-status ControlType.StatusBar 本目录的跳过规则已保存 observed")

    transport("暂停")
    transport("播放")
    position, age = clock("open")
    if stage in ("next", "erase"):
        if not (15 <= position < 23 and age + 7 < position <= age + 15.5):
            raise RuntimeError("missing intro skip or ambiguous opening time")
    elif not (1 <= position < 8 and position <= age + 0.5):
        raise RuntimeError("fresh episode did not start at the beginning")

    empty, first, both = (0, 0), (15, 0), (15, 12)
    if stage == "save":
        seek(15.5)
        edit("intro", empty, first, cancel=True)
        edit("intro", empty, first)
        seek(27.5)
        edit("outro", first, both, undo=True)
        settings(*both, undo=True)
        close()
    elif stage == "next":
        settings(*both)
        close()
        for target, name in ((4.5, "manual-intro"), (36.5, "manual-credits"), (31.5, "crossing")):
            seek(target)
            transport("播放")
            transport("暂停")
            if name != "crossing":
                transport("播放")
                value, elapsed = clock(name)
                if not (1 <= value - target < 3 and abs(value - target - elapsed) < 0.7):
                    raise RuntimeError(f"unexpected jump on {name}")
                continue
            # The new episode lasts 46 s. Its last 12 s start at 34 s,
            # not the 28 s boundary of the episode used to edit the rule.
            value, elapsed = clock("crossing")
            transport("重新播放")
            end, finished = clock("end")
            if not (33.3 <= value < 34 and abs(value - target - elapsed) < 0.7
                    and end == total and elapsed < finished and 2 <= finished < 5):
                raise RuntimeError("missing uninterrupted crossing or early end")
    elif stage == "erase":
        edit("clear", both, empty)
        edit("undo", empty, both, undo=True)
        edit("clear", both, empty)
        settings(*empty, undo=True)
        close()
    else:
        settings(*empty)
        close()
    expect("nodes removed")
    if next(rows, None) is not None:
        raise RuntimeError(f"{stage} extra UIA observations")
    return " ".join(clocks)


class Trial(forward.Trial):
    def episode(self, parent, stage, path):
        shell = Path(self.env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        script = helper(stage)
        with self.window("--profile-dir", parent, "--", path) as player:
            env = dict(self.env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_STAGE=stage, IRIS_UIA_M2="1")
            try:
                output = profile._command(
                    [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", script],
                    self.root, env, 60,
                )
            except RuntimeError as error:
                raise RuntimeError(f"{stage} UIA failed ({error})") from None
            return validate(player.pid, stage, output)

    def exercise(self):
        # An ordinary build rejects the option before opening a player.
        if b"usage: iris " not in self.run("--probe-video", rejected=True):
            raise RuntimeError("an ordinary build without devtools is required")
        paths = make_inputs(self.root)
        media = restart.snapshot(self.root / "media")
        parent = self.root / "普通资料"
        parent.mkdir()
        if self.run("--profile-dir", parent, "--init-profile") != b"iris-next: profile initialized\n":
            raise RuntimeError("profile initialization not confirmed")
        selected = parent / "iris-next"
        restart.check_initialized(selected)
        marker = Path("iris-next/profile.id")
        identity = restart.snapshot(parent)[marker]
        reports = {}
        for stage, path in paths.items():
            reports[stage] = self.episode(parent, stage, path)
            if (restart.snapshot(parent).get(marker) != identity or any(self.root.glob("iris-next-dev-*"))
                    or restart.snapshot(self.root / "media") != media):
                raise RuntimeError(f"{stage} profile identity or generated media changed")
            if self.run("--profile-dir", parent, "--verify-profile") != b"iris-next: profile verified\n":
                raise RuntimeError(f"{stage} profile lock not released")
        return reports


def run(binary):
    if sys.platform != "win32":
        raise RuntimeError("folder skip UIA requires a visible Windows desktop")
    binary = binary.resolve(strict=True)
    if not binary.is_file() or binary.suffix.lower() != ".exe":
        raise RuntimeError("expected an ordinary Iris executable")
    with tempfile.TemporaryDirectory(prefix="iris-skip-uia-") as temp:
        root = Path(temp).resolve()
        env = restart.environment("windows", root, os.environ)
        if not env.get("SYSTEMROOT"):
            raise RuntimeError("Windows system directory unavailable")
        reports = Trial(binary, root, env).exercise()
    # Only bounded numeric values parsed from the validated UIA transcript.
    # Open uses process age. Subsequent samples use time since pressing Play.
    for stage, report in reports.items():
        print(f"{stage} {report}")
    print("Verified Windows folder skips (15s intro, 12s credits), nested isolation, undo and clear")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ordinary-bin", type=Path, required=True, help="Iris Next built without devtools")
    try:
        run(parser.parse_args().ordinary_bin)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Folder skip launch or cleanup failed ({type(error).__name__})")
