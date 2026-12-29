"""Exercise per-window workspaces in ordinary Iris on an idle Windows desktop.

The probe uses a fresh profile and synthetic media. It sends Tab and Return
only to its own checked foreground window. No file or source picker is opened.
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
    from . import probe_profile_uia as profile
else:
    import probe_forward_uia as forward
    import probe_profile_uia as profile


# Reuse the visible desktop probe's PID/foreground guards and the filtered
# command palette. Exclude their scenarios and shutdown actions.
def section(script, start=None, end=None):
    for anchor in (start, end):
        if anchor and script.count(anchor) != 1:
            raise RuntimeError("unrecognized Windows UIA helper")
    return script[script.index(start) if start else 0:script.index(end) if end else None]


def helper(stage):
    if stage == "pair":
        source = forward.UIA
        return (section(source, end="\n    if ($close -ne [IntPtr]::Zero) {")
                + PAIR + ERRORS)
    if stage not in ("configure", "restore"):
        raise RuntimeError("unknown workspace stage")
    source = profile.base.UIA
    return (section(source, end="\n    function Test-IrisVideo()")
            + section(source, "\n    function Get-IrisDialog()", "\n    function Get-IrisReturn()")
            + section(profile.PROFILE, "\n    function Get-ProfileSearch(", "\n    function Get-ProfileReturn()")
            + WORKSPACE + (CONFIGURE if stage == "configure" else RESTORE)
            + ERRORS)


# Match profile._command's redacted error format. Only fixed operation IDs,
# stages and failure categories cross the watchdog boundary.
ERRORS = r"""
} catch {
    $problem = $_
    $reason = switch -CaseSensitive ($problem.Exception.Message) {
        'wrong owner' { 'owner' }
        'foreign owner' { 'foreign' }
        'player exited' { 'exited' }
        'timed out' { 'timeout' }
        'foreground changed' { 'inactive' }
        'ambiguous node' { 'duplicate' }
        'unsafe action' { 'blocked' }
        'wrong control' { 'role' }
        'wrong availability' { 'enabled' }
        'retired action accepted' { 'accepted' }
        'target no longer focused' { 'focus' }
        default { 'failed' }
    }
    $code = $stage + '-' + $reason
    if ($script:editPhase) { $code = $script:editPhase + '-' + $code }
    if ($code -cnotmatch '^[a-z][a-z0-9_-]{0,63}$') { $code = 'workspace-failed' }
    [Console]::Error.WriteLine(('UIA {0} line {1} {2}' -f $code, $problem.InvocationInfo.ScriptLineNumber,
        $problem.Exception.GetBaseException().GetType().Name))
    exit 1
}
"""


WORKSPACE = r"""
    $stage = 'workspace'
    if ($player.SessionId -eq 0 -or $handle.ToInt64() -ne [long]$env:IRIS_UIA_LIVE) {
        throw 'wrong window'
    }
    [Console]::WriteLine(('{0} live {1}' -f $player.Id, $handle.ToInt64()))
    $privateMode = $false
    $null = Get-IrisFocus 'transport' '暂停' $true

    # Preset changes retire every control. FindAll can return an old peer
    # which vanishes before Current.ProcessId is read. Poll only this read,
    # as for profile page transitions. Never retry an input or ownership error.
    function Wait-WorkspaceMount($id, $phase, $label, $previous = $null) {
        $selector = [System.Windows.Automation.PropertyCondition]::new($element::AutomationIdProperty, $id)
        $step = $id + '-' + $phase
        return Wait-Iris $step {
            $script:stage = $step + '-root'
            Assert-IrisOwner $window
            $items = $window.FindAll($scope, $selector)
            if ($items.Count -gt 1) { throw 'ambiguous node' }
            if (!$items.Count) {
                $script:stage = $step + '-missing'
                if ($null -eq $label) { return $true }
                return
            }
            $script:stage = $step + '-lookup'
            try {
                $candidate = $items[0]
                $owner = $candidate.Current.ProcessId
                if ($null -eq $owner) { $script:stage = $step + '-stale'; return }
                if ($owner -ne $player.Id) { throw 'foreign owner' }
                if ($null -eq $label -or ($null -ne $previous -and
                    ($candidate.GetRuntimeId() -join ',') -ceq $previous)) {
                    $script:stage = $step + '-previous'
                    return
                }
                if ($candidate.Current.Name -cne $label) { $script:stage = $step + '-label'; return }
            } catch [System.Windows.Automation.ElementNotAvailableException] {
                $script:stage = $step + '-stale'
                return
            }
            $script:stage = $step + '-bound'
            Assert-IrisOwner $candidate
            return $candidate
        }
    }

    function Test-Workspace($phase, $title, $side) {
        $bar = Wait-WorkspaceMount 'workspace-bar' $phase ('当前窗口工作区 · ' + $title)
        $area = $bar.Current.BoundingRectangle
        $frame = $window.Current.BoundingRectangle
        $delta = $area.Left + $area.Width / 2 - $frame.Left - $frame.Width / 2
        if ($bar.Current.ControlType -ne $types::Group -or $bar.Current.IsOffscreen -or
            $area.IsEmpty -or $frame.IsEmpty -or $area.Width -le 0 -or $area.Height -le 0 -or
            !$frame.IntersectsWith($area) -or $delta -eq 0 -or ($delta -gt 0) -ne ($side -ceq 'right')) {
            throw 'wrong workspace location'
        }
        Write-IrisNode $bar $side
    }

    function Invoke-Workspace($id, $enter = $false) {
        $script:stage = $id + '-action'
        $item = $script:focused
        Assert-IrisOwner $item
        # File, source, reference, import and export buttons are never invoked.
        if ($id -cnotin 'open-palette', 'palette-cycle_preset', 'workspace-toggle_pause',
            'workspace-next', 'workspace-edit', 'workspace-side', 'workspace-buttons',
            'workspace-source-choice', 'workspace-reference-choice', 'workspace-theme',
            'workspace-apply', 'workspace-restore' -or
            $item.Current.AutomationId -cne $id -or !$item.Current.HasKeyboardFocus -or
            !$item.Current.IsEnabled -or !$item.Equals((Find-IrisNode $id))) { throw 'unsafe action' }
        if ($enter) { Send-IrisKey 13 } else { Invoke-IrisButton $item }
    }

    function Confirm-WorkspaceEdit($id, $label, $enter) {
        $script:stage = $id + '-before'
        $old = $script:focused
        Assert-IrisOwner $old
        $pattern = $old.GetCurrentPattern($invoke)
        $prior = $old.GetRuntimeId() -join ','
        if (!$prior) { throw 'missing runtime id' }
        Invoke-Workspace $id $enter
        $null = Wait-WorkspaceMount $id 'rebind' $label $prior
        $script:editPhase = 'recheck'
        $null = Get-IrisFocus $id $label $false
        $script:editPhase = $null
        Test-IrisRetired ($id.Substring('workspace-'.Length)) { $pattern.Invoke() }
    }

    function Read-Clock($label) {
        $button = Find-IrisNode 'transport'
        $slider = Find-IrisNode 'position'
        if (!$button -or $button.Current.Name -cne $label) { return }
        if ($button.Current.ControlType -ne $types::Button -or !$button.Current.IsEnabled -or
            !$slider -or $slider.Current.ControlType -ne $types::Slider -or
            !$slider.Current.IsEnabled -or $slider.Current.Name -cne '播放进度') { throw 'lost transport' }
        $value = $slider.GetCurrentPattern($range).Current
        if ($value.IsReadOnly -or $value.Minimum -ne 0 -or $value.Maximum -ne 90) { throw 'wrong clock' }
        return [pscustomobject]@{ Node = $slider; Time = $value.Value; Total = $value.Maximum }
    }

    function Test-Clock($point, $state) {
        $label = if ($state -ceq 'playing') { '暂停' } else { '播放' }
        $start = Wait-Iris ('clock-' + $point) { Read-Clock $label }
        $watch = [Diagnostics.Stopwatch]::StartNew()
        Start-Sleep -Milliseconds 1600
        $end = Read-Clock $label
        if (!$end -or !$start.Node.Equals($end.Node)) { throw 'replaced position' }
        [Console]::WriteLine(([string]::Format([cultureinfo]::InvariantCulture,
            '{0} clock {1} {2} {3:F3}/{4:F3}/{5:F3} {6}', $player.Id, $point, $state,
            $start.Time, $end.Time, $end.Total, $watch.ElapsedMilliseconds)))
    }
"""

CONFIGURE = r"""
    Test-Clock 'original' 'playing'
    $null = Get-IrisFocus 'open-palette' '命令面板' $true
    Invoke-Workspace 'open-palette'
    $page = Get-IrisDialog
    if ($page.Current.Name -cne '命令面板') { throw 'wrong dialog' }
    $preset = Get-ProfileResult $page 'cycle_preset' 'palette-cycle_preset' '循环切换工作区预设'
    $oldPalette = $preset.GetCurrentPattern($invoke)
    Invoke-Workspace 'palette-cycle_preset' $true
    Test-Workspace 'browse' '浏览' 'right'
    $null = Get-IrisFocus 'workspace-restore' '恢复此窗口原有设置' $false
    Test-IrisRetired 'palette' { $oldPalette.Invoke() }
    Test-Clock 'activated' 'playing'
    $null = Get-IrisTab 'workspace-open_prev' '上一个媒体'
    $pause = Get-IrisTab 'workspace-toggle_pause' '播放 / 暂停'
    $oldBrowse = $pause.GetCurrentPattern($invoke)
    Invoke-Workspace 'workspace-toggle_pause'
    Test-Clock 'browse' 'paused'
    $null = Get-IrisTab 'workspace-open_next' '下一个媒体'
    $null = Get-IrisTab 'workspace-toggle_mute' '静音 / 取消静音'
    $null = Get-IrisTab 'workspace-source' '选择本地文件夹…'
    $null = Get-IrisTab 'workspace-reference' '新建参考窗…'
    $null = Get-IrisTab 'workspace-edit' '调整预设…'
    $next = Get-IrisTab 'workspace-next' '切换预设'
    $oldNext = $next.GetCurrentPattern($invoke)
    Invoke-Workspace 'workspace-next' $true

    Test-Workspace 'compare' '逐帧对照' 'left'
    $null = Get-IrisFocus 'workspace-restore' '恢复此窗口原有设置' $false
    Test-IrisRetired 'browse' { $oldBrowse.Invoke() }
    Test-IrisRetired 'switch' { $oldNext.Invoke() }
    Test-Clock 'compare' 'paused'
    $null = Get-IrisTab 'workspace-frame_back' '上一帧'
    $null = Get-IrisTab 'workspace-toggle_pause' '播放 / 暂停'
    Invoke-Workspace 'workspace-toggle_pause' $true
    Test-Clock 'resumed' 'playing'
    $null = Get-IrisTab 'workspace-frame_forward' '下一帧'
    $null = Get-IrisTab 'workspace-toggle_fullscreen' '切换全屏'
    $null = Get-IrisTab 'workspace-source' '浏览 WebDAV 来源…'
    $null = Get-IrisTab 'workspace-reference' '新建静音预览窗…'
    $null = Get-IrisTab 'workspace-edit' '调整预设…'
    Invoke-Workspace 'workspace-edit' $true

    Test-Workspace 'edit' '调整预设' 'left'
    $null = Get-IrisFocus 'workspace-side' '控件位置 · 左侧' $false
    Confirm-WorkspaceEdit 'workspace-side' '控件位置 · 右侧' $true
    $null = Get-IrisTab 'workspace-clock' '时间 · 显示'
    $script:editPhase = 'tab'
    $null = Get-IrisTab 'workspace-buttons' '切换按钮组 · 上一帧 · 播放 / 暂停 · 下一帧 · 切换全屏'
    $script:editPhase = $null
    Confirm-WorkspaceEdit 'workspace-buttons' '切换按钮组 · 快退 · 播放 / 暂停 · 快进 · 切换播放循环模式' $true
    $null = Get-IrisTab 'workspace-source-choice' '来源 · 浏览 WebDAV 来源…'
    Confirm-WorkspaceEdit 'workspace-source-choice' '来源 · 隐藏' $false
    $null = Get-IrisTab 'workspace-reference-choice' '双窗 · 新建静音预览窗…'
    Confirm-WorkspaceEdit 'workspace-reference-choice' '双窗 · 隐藏' $false
    $null = Get-IrisTab 'workspace-theme' '主题 · 跟随本窗'
    Confirm-WorkspaceEdit 'workspace-theme' '主题 · 石墨模块' $true
    Confirm-WorkspaceEdit 'workspace-theme' '主题 · OLED 纯黑暗房' $false
    $apply = Get-IrisFocus 'workspace-apply' '保存并应用到本窗' $true
    $oldApply = $apply.GetCurrentPattern($invoke)
    Invoke-Workspace 'workspace-apply' $true
    Test-Workspace 'personal' '我的预设' 'right'
    $null = Get-IrisFocus 'workspace-restore' '恢复此窗口原有设置' $false
    Test-IrisRetired 'apply' { $oldApply.Invoke() }
    foreach ($id in 'workspace-source', 'workspace-reference', 'workspace-draft', 'workspace-frame_back') {
        if (Find-IrisNode $id) { throw 'unexpected retained control' }
    }
    $null = Get-IrisTab 'workspace-seek_back' '快退'
    $null = Get-IrisTab 'workspace-toggle_pause' '播放 / 暂停'
    $null = Get-IrisTab 'workspace-seek_forward' '快进'
    $null = Get-IrisTab 'workspace-cycle_playback_mode' '切换播放循环模式'
    $null = Get-IrisTab 'workspace-edit' '调整预设…'
    Test-Clock 'personal' 'playing'
"""

RESTORE = r"""
    Test-Workspace 'restore' '我的预设' 'right'
    $restore = Get-IrisFocus 'workspace-restore' '恢复此窗口原有设置' $true
    $oldRestore = $restore.GetCurrentPattern($invoke)
    $oldPersonal = (Find-IrisNode 'workspace-toggle_pause').GetCurrentPattern($invoke)
    Invoke-Workspace 'workspace-restore' $true
    $null = Wait-WorkspaceMount 'workspace-bar' 'remove' $null
    foreach ($id in 'workspace-restore', 'workspace-toggle_pause', 'workspace-edit', 'workspace-seek_forward') {
        if (Find-IrisNode $id) { throw 'retained personal preset' }
    }
    Test-IrisRetired 'restore' { $oldRestore.Invoke() }
    Test-IrisRetired 'personal' { $oldPersonal.Invoke() }
    # The retired toolbar returned keyboard focus to the window root.
    # Tab must reach the first normal button without a corrective SetFocus.
    Assert-IrisOwner $window
    if (!$m2 -or ![IrisProbe.Window]::PostKey($handle, $player.Id, 9)) { throw 'lost focus' }
    $null = Get-IrisFocus 'open' '打开文件' $false
    $null = Get-IrisTab 'transport' '暂停'
    Test-Clock 'restored' 'playing'
"""

PAIR = r"""
    $stage = 'workspace-pair'
    $frames = @(Get-Frames)
    $live = [IntPtr]::new([long]$env:IRIS_UIA_LIVE)
    $peer = [IntPtr]::new([long]$env:IRIS_UIA_PEER)
    if ($frames.Count -ne 2 -or $live -eq $peer -or $live -notin $frames -or $peer -notin $frames) {
        throw 'wrong workspace windows'
    }
    foreach ($frame in $live, $peer) {
        $sample = Read-Frame $frame
        if (!$sample -or $sample.Mode -cne 'normal') { throw 'unexpected window' }
        $window = $element::FromHandle($frame)
        $bar = Get-Node $frame $window 'workspace-bar'
        $seek = Get-Node $frame $window 'workspace-seek_forward'
        $restore = Get-Node $frame $window 'workspace-restore'
        if ($frame -eq $live) {
            if ($sample.Total -ne 90 -or !$bar -or $bar.Current.ControlType -ne $types::Group -or
                $bar.Current.Name -cne '当前窗口工作区 · 我的预设' -or !$seek -or !$restore) {
                throw 'lost personal workspace'
            }
            $expectedState = 'personal'
        } else {
            if ($sample.Total -ne 50 -or $bar -or $seek -or $restore) { throw 'inherited workspace' }
            $expectedState = 'default'
        }
        Assert-Owner $frame $window
        [Console]::WriteLine(('{0} {1} {2}' -f $sample.Pid, $sample.Frame, $expectedState))
    }
"""


_SAMPLE = re.compile(r"([0-9]{1,2}\.[0-9]{3})/([0-9]{1,2}\.[0-9]{3})/90\.000 ([0-9]{4})")


def validate(pid, hwnd, stage, output, previous=0):
    if any(type(value) is not int or value <= 0 for value in (pid, hwnd)):
        raise RuntimeError("invalid workspace target")
    rows = output.splitlines()
    expected = [f"live {hwnd}"]

    def button(name, label):
        expected.append(f"{name} ControlType.Button {label} focus=True")

    def group(title, side):
        expected.append(f"workspace-bar ControlType.Group 当前窗口工作区 · {title} {side}")
        if title != "调整预设":
            button("workspace-restore", "恢复此窗口原有设置")

    def clock(point, state):
        nonlocal previous
        prefix = f"{pid} clock {point} {state} "
        row = rows[len(expected)] if len(expected) < len(rows) else ""
        match = _SAMPLE.fullmatch(row.removeprefix(prefix))
        if not row.startswith(prefix) or not match:
            raise RuntimeError(f"missing workspace clock at {point}")
        first, last, ms = map(float, match.groups())
        if (not 1200 <= ms <= 6000 or not previous - 0.05 <= first < 90 or last >= 90
                or (state == "playing" and not 0.4 <= last - first <= ms / 1000 + 1.2)
                or (state == "paused" and abs(last - first) > 0.05)
                or (point == "compare" and abs(first - previous) > 0.05)):
            raise RuntimeError(f"unexpected workspace clock at {point}")
        previous = last
        expected.append(row.removeprefix(f"{pid} "))

    button("transport", "暂停")
    if stage == "configure":
        clock("original", "playing")
        button("open-palette", "命令面板")
        expected.extend(("dialog ControlType.Window 命令面板 background=hidden",
                         "palette-search ControlType.Edit 搜索命令和设置 focus=True", "text cycle_preset"))
        button("palette-cycle_preset", "循环切换工作区预设")
        group("浏览", "right")
        expected.append("retired palette rejected")
        clock("activated", "playing")
        button("workspace-open_prev", "上一个媒体")
        button("workspace-toggle_pause", "播放 / 暂停")
        clock("browse", "paused")
        button("workspace-open_next", "下一个媒体")
        button("workspace-toggle_mute", "静音 / 取消静音")
        button("workspace-source", "选择本地文件夹…")
        button("workspace-reference", "新建参考窗…")
        button("workspace-edit", "调整预设…")
        button("workspace-next", "切换预设")
        group("逐帧对照", "left")
        expected.extend(("retired browse rejected", "retired switch rejected"))
        clock("compare", "paused")
        button("workspace-frame_back", "上一帧")
        button("workspace-toggle_pause", "播放 / 暂停")
        clock("resumed", "playing")
        button("workspace-frame_forward", "下一帧")
        button("workspace-toggle_fullscreen", "切换全屏")
        button("workspace-source", "浏览 WebDAV 来源…")
        button("workspace-reference", "新建静音预览窗…")
        button("workspace-edit", "调整预设…")
        group("调整预设", "left")
        button("workspace-side", "控件位置 · 左侧")
        button("workspace-side", "控件位置 · 右侧")
        expected.append("retired side rejected")
        button("workspace-clock", "时间 · 显示")
        button("workspace-buttons", "切换按钮组 · 上一帧 · 播放 / 暂停 · 下一帧 · 切换全屏")
        button("workspace-buttons", "切换按钮组 · 快退 · 播放 / 暂停 · 快进 · 切换播放循环模式")
        expected.append("retired buttons rejected")
        button("workspace-source-choice", "来源 · 浏览 WebDAV 来源…")
        button("workspace-source-choice", "来源 · 隐藏")
        expected.append("retired source-choice rejected")
        button("workspace-reference-choice", "双窗 · 新建静音预览窗…")
        button("workspace-reference-choice", "双窗 · 隐藏")
        expected.append("retired reference-choice rejected")
        button("workspace-theme", "主题 · 跟随本窗")
        button("workspace-theme", "主题 · 石墨模块")
        expected.append("retired theme rejected")
        button("workspace-theme", "主题 · OLED 纯黑暗房")
        expected.append("retired theme rejected")
        button("workspace-apply", "保存并应用到本窗")
        group("我的预设", "right")
        expected.append("retired apply rejected")
        button("workspace-seek_back", "快退")
        button("workspace-toggle_pause", "播放 / 暂停")
        button("workspace-seek_forward", "快进")
        button("workspace-cycle_playback_mode", "切换播放循环模式")
        button("workspace-edit", "调整预设…")
        clock("personal", "playing")
    elif stage == "restore":
        group("我的预设", "right")
        expected.extend(("retired restore rejected", "retired personal rejected"))
        button("open", "打开文件")
        button("transport", "暂停")
        clock("restored", "playing")
    else:
        raise RuntimeError("unknown workspace stage")
    profile.base._compare(pid, output, expected)
    return previous


def validate_pair(pid, primary, peer, output):
    if any(type(value) is not int or value <= 0 for value in (pid, primary, peer)) or primary == peer:
        raise RuntimeError("invalid workspace handles")
    profile.base._compare(pid, output, (f"{primary} personal", f"{peer} default"))


class Trial(forward.Trial):
    def workspace(self, player, stage, windows):
        if player.poll() is not None:
            raise RuntimeError("workspace owner exited early")
        hwnd, previous = windows[90]
        peer = windows[50][0] if stage == "pair" else 0
        shell = Path(self.env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        env = dict(self.env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_LIVE=str(hwnd),
                   IRIS_UIA_PEER=str(peer), IRIS_UIA_M2="1", IRIS_UIA_COUNT="2", IRIS_UIA_CLOSE="0")
        report = profile._command(
            [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", helper(stage)],
            self.root, env, 40 if stage == "configure" else 15,
        )
        if player.poll() is not None:
            raise RuntimeError("workspace owner exited during observation")
        if stage == "pair":
            validate_pair(player.pid, hwnd, peer, report)
        else:
            windows[90] = hwnd, validate(player.pid, hwnd, stage, report, previous)

    def exercise(self):
        restart = forward.restart
        if b"usage: iris " not in self.run("--probe-video", rejected=True):
            raise RuntimeError("an ordinary build without devtools is required")
        first, second, _ = forward.make_inputs(self.root)
        media = restart.snapshot(first.parent)
        parent = self.root / "普通资料"
        parent.mkdir()
        selector = ("--profile-dir", parent)
        if self.run(*selector, "--init-profile") != b"iris-next: profile initialized\n":
            raise RuntimeError("profile initialization not confirmed")
        selected = parent / "iris-next"
        restart.check_initialized(selected)
        marker = restart.snapshot(selected)[Path("profile.id")]

        with self.window(*selector, "--", first) as player:
            original = self.observe(player, (90,))
            self.workspace(player, "configure", original)
            # A second ordinary open creates a peer without a system picker.
            if self.run(*selector, "--", second):
                raise RuntimeError("unexpected output from second process")
            pair = self.observe(player, (90, 50), original)
            self.workspace(player, "pair", pair)
            self.close(player, pair, 50)
            survivor = self.observe(player, (90,), {90: pair[90]})
            self.workspace(player, "restore", survivor)
            self.close(player, survivor, 90)

        if self.run(*selector, "--verify-profile") != b"iris-next: profile verified\n":
            raise RuntimeError("profile lease was not released")
        if (any(self.root.glob("iris-next-dev-*")) or restart.snapshot(first.parent) != media
                or restart.snapshot(selected).get(Path("profile.id")) != marker):
            raise RuntimeError("unexpected change to fixture, identity or session ownership")


def run(binary):
    if sys.platform != "win32":
        raise RuntimeError("workspace UIA requires a visible Windows desktop")
    binary = binary.resolve(strict=True)
    if not binary.is_file() or binary.suffix.lower() != ".exe":
        raise RuntimeError("expected an ordinary Iris executable")
    with tempfile.TemporaryDirectory(prefix="iris-workspace-uia-") as temp:
        root = Path(temp).resolve()
        env = forward.restart.environment("windows", root, os.environ)
        if not env.get("SYSTEMROOT"):
            raise RuntimeError("Windows system directory unavailable")
        Trial(binary, root, env).exercise()
    print("Verified workspace presets, playback, keyboard focus, retired controls, peer isolation and restore")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ordinary-bin", type=Path, required=True, help="Iris Next built without devtools")
    try:
        run(parser.parse_args().ordinary_bin)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Workspace launch or cleanup failed ({type(error).__name__})")
