"""Exercise Windows UI Automation against an ordinary Iris window on a visible desktop.

Use an idle desktop. The probe stops on foreground loss. Its ten-second red/blue
clip and optional silent chapter track are synthetic. These UIA actions do not
exercise a hardware keyboard, IME, screen reader, or compositor.

--local-accessibility uses the devtools build with disposable ordinary and
private windows. It also runs the existing isolated feedback restart probe.
--shortcuts sends only directed window messages to the foreground player.
--shortcut-import uses the same player's owner-pinned file picker with one
temporary, prevalidated video keymap. Both use the ordinary desktop build.
"""
import argparse
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import tempfile

if __package__:
    from .probe_native_window import environment, write_clip
else:
    from probe_native_window import environment, write_clip


def write_chapters(path: Path) -> None:
    """Synthetic 18 s Matroska with silence, using the iris-media chapter test's layout."""
    def element(tag, payload):
        # Fixed four-byte EBML lengths, including for the 1604-byte SimpleBlocks.
        return (tag.to_bytes((tag.bit_length() + 7) // 8, "big")
                + struct.pack(">I", 0x10000000 | len(payload)) + payload)

    header = (element(0x4286, b"\x01") + element(0x42F7, b"\x01")
              + element(0x42F2, b"\x04") + element(0x42F3, b"\x08")
              + element(0x4282, b"matroska") + element(0x4287, b"\x04") + element(0x4285, b"\x02"))
    info = (element(0x2AD7B1, struct.pack(">I", 1_000_000)) + element(0x4489, struct.pack(">d", 18000.0))
            + element(0x4D80, b"Iris") + element(0x5741, b"Iris"))
    audio = (element(0xB5, struct.pack(">d", 8000.0)) + element(0x9F, b"\x01") + element(0x6264, b"\x10"))
    track = (element(0xD7, b"\x01") + element(0x73C5, b"\x01") + element(0x83, b"\x02")
             + element(0x86, b"A_PCM/INT/LIT") + element(0xE1, audio))
    chapters = b"".join(
        element(0xB6, element(0x73C4, bytes([index]))
                + element(0x91, struct.pack(">Q", seconds * 1_000_000_000))
                + element(0x80, element(0x85, b"same; # stop")))
        for index, seconds in enumerate((0, 6, 12), 1)
    )
    cluster = element(0xE7, b"\x00") + b"".join(
        element(0xA3, struct.pack(">BhB", 0x81, ms, 0x80) + bytes(1600))
        for ms in range(0, 18000, 100)
    )
    segment = (element(0x1549A966, info) + element(0x1654AE6B, element(0xAE, track))
               + element(0x1043A770, element(0x45B9, chapters)) + element(0x1F43B675, cluster))
    with path.open("xb") as clip:
        clip.write(element(0x1A45DFA3, header) + element(0x18538067, segment))


# Run UIA outside the player and the Python watchdog. A blocked provider must
# not prevent teardown. No desktop searches, global keystrokes or screenshots.
UIA = r"""
$ErrorActionPreference = 'Stop'
$stage = 'startup'
try {
    [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
    Add-Type -AssemblyName UIAutomationClient
    Add-Type -AssemblyName UIAutomationTypes
    $element = [System.Windows.Automation.AutomationElement]
    $scope = [System.Windows.Automation.TreeScope]::Descendants
    $types = [System.Windows.Automation.ControlType]
    $invoke = [System.Windows.Automation.InvokePattern]::Pattern
    $range = [System.Windows.Automation.RangeValuePattern]::Pattern
    $player = [Diagnostics.Process]::GetProcessById([int]$env:IRIS_UIA_PID)

    $m2 = $env:IRIS_UIA_M2 -ceq '1'
    # GPUI translates WM_KEYDOWN from its message queue. Do not activate
    # a window, attach an input thread, or send events to the desktop.
    Add-Type -Namespace IrisProbe -Name Window -MemberDefinition @'
[DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
[DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out int owner);
[DllImport("user32.dll", ExactSpelling=true)] static extern uint MapVirtualKeyW(uint key, uint mode);
[DllImport("user32.dll", ExactSpelling=true)]
static extern bool PostMessageW(IntPtr hwnd, uint message, IntPtr key, IntPtr flags);

public static bool Active(IntPtr hwnd, int pid) {
    int owner;
    return hwnd != IntPtr.Zero && GetWindowThreadProcessId(hwnd, out owner) != 0
        && owner == pid && GetForegroundWindow() == hwnd;
}

public static bool PostKey(IntPtr hwnd, int pid, int key) {
    // Tab, Return, Escape, Page Up/Down and Left/Right only.
    if (key != 9 && key != 13 && key != 27 && key != 33 && key != 34 && key != 37 && key != 39)
        return false;
    int scan = (int)MapVirtualKeyW((uint)key, 0);
    int down = 1 | (scan << 16) | (key >= 33 ? 1 << 24 : 0);
    int up = down | unchecked((int)0xc0000000);
    return scan != 0 && Active(hwnd, pid) && PostMessageW(hwnd, 0x100, (IntPtr)key, (IntPtr)down)
        && Active(hwnd, pid) && PostMessageW(hwnd, 0x101, (IntPtr)key, (IntPtr)up);
}
'@

    function Wait-Iris($step, $read, $limit = 6000) {
        $script:stage = $step
        $timer = [Diagnostics.Stopwatch]::StartNew()
        do {
            if ($player.HasExited) { throw 'player exited' }
            $result = & $read
            if ($result) { return $result }
            Start-Sleep -Milliseconds 60
        } while ($timer.ElapsedMilliseconds -lt $limit)
        throw 'timed out'
    }

    $handle = Wait-Iris 'window' {
        $player.Refresh()
        if ($player.MainWindowHandle -ne [IntPtr]::Zero) { $player.MainWindowHandle }
    }
    # A process launched by a background terminal need not own the foreground.
    # Only the initial, PID-checked UIA focus action may establish it. All
    # simulated keys require the same active HWND before and during dispatch.
    $script:foreground = [IrisProbe.Window]::Active($handle, $player.Id)
    $window = $element::FromHandle($handle)

    function Assert-IrisOwner($node) {
        $player.Refresh()
        if ($player.HasExited -or $player.MainWindowHandle -ne $handle -or
            $window.Current.ProcessId -ne $player.Id -or $node.Current.ProcessId -ne $player.Id) {
            throw 'wrong owner'
        }
        if ($script:foreground -and ![IrisProbe.Window]::Active($handle, $player.Id)) {
            $script:stage = 'foreground'
            throw 'foreground changed'
        }
    }
    Assert-IrisOwner $window

    function Find-IrisNode($id, $parent = $window) {
        Assert-IrisOwner $parent
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::AutomationIdProperty, $id)
        $nodes = $parent.FindAll($scope, $condition)
        if ($nodes.Count -gt 1) { throw 'ambiguous node' }
        if ($nodes.Count -eq 1) {
            Assert-IrisOwner $nodes[0]
            return $nodes[0]
        }
    }

    function Write-IrisNode($node, $state, $disabled = $false) {
        Assert-IrisOwner $node
        $info = $node.Current
        if ($info.IsEnabled -eq $disabled) { throw 'wrong availability' }
        $id = $info.AutomationId
        if ($info.ControlType -eq $types::Window) { $id = 'dialog' }
        [Console]::WriteLine(('{0} {1} {2} {3} {4}' -f $info.ProcessId, $id,
            $info.ControlType.ProgrammaticName, $info.Name, $state))
    }

    # Never retry an action. Wait only for its observable result.
    function Get-IrisFocus($id, $label, $move, $parent = $window) {
        $node = Wait-Iris $id {
            $item = Find-IrisNode $id $parent
            if ($item -and $item.Current.Name -ceq $label) { $item }
        }
        $role = if ($id -eq 'seek-field') { $types::Edit }
                elseif ($id -in 'position', 'volume') { $types::Slider }
                else { $types::Button }
        if ($node.Current.ControlType -ne $role -or !$node.Current.IsKeyboardFocusable) {
            throw 'wrong control'
        }
        if ($move) {
            Assert-IrisOwner $node
            if (!$script:foreground -and $id -ne 'transport') { throw 'unexpected initial focus' }
            $node.SetFocus()
            if (!$script:foreground) {
                $null = Wait-Iris 'foreground' { [IrisProbe.Window]::Active($handle, $player.Id) }
                $script:foreground = $true
            }
        }
        $null = Wait-Iris ($id + '-focus') { $node.Current.HasKeyboardFocus }
        $script:focused = $node
        Write-IrisNode $node ('focus=' + $node.Current.HasKeyboardFocus)
        return $node
    }

    function Send-IrisKey($key) {
        Assert-IrisOwner $script:focused
        if (!$m2 -or !$script:focused.Current.HasKeyboardFocus -or
            ![IrisProbe.Window]::PostKey($handle, $player.Id, $key)) {
            throw 'target no longer focused'
        }
    }

    function Get-IrisTab($id, $label) {
        Send-IrisKey 9
        # Read the next target without correcting the focus ourselves.
        return Get-IrisFocus $id $label $false
    }

    function Invoke-IrisButton($button) {
        Assert-IrisOwner $button
        if ($button.Current.ControlType -ne $types::Button -or !$button.Current.IsEnabled) {
            throw 'button not available'
        }
        $button.GetCurrentPattern($invoke).Invoke()
    }

    function Test-IrisRetired($id, $action) {
        $script:stage = 'retired-' + $id
        Assert-IrisOwner $window
        try {
            & $action
            throw 'retired action accepted'
        } catch [System.Windows.Automation.ElementNotAvailableException] {
            [Console]::WriteLine(('{0} retired {1} rejected' -f $player.Id, $id))
        }
    }

    function Test-IrisStatus($id, $label) {
        $node = Wait-Iris $id {
            $item = Find-IrisNode $id
            if ($item -and $item.Current.Name -ceq $label) { $item }
        }
        if ($node.Current.ControlType -ne $types::StatusBar) { throw 'wrong status' }
        Write-IrisNode $node 'observed'
    }

    function Test-IrisVideo() {
        Test-IrisStatus 'input-status' '1/2  已选媒体  Iris 红 蓝 #1.y4m'
        foreach ($id in 'input-play', 'chapter-position', 'prev-chapter', 'next-chapter') {
            if (Find-IrisNode $id) { throw 'unexpected control for video' }
        }
    }

    function Pause-IrisTrack() {
        $button = Get-IrisFocus 'transport' '暂停' $true
        Invoke-IrisButton $button
        return Get-IrisFocus 'transport' '播放' $false
    }

    function Open-IrisChapters() {
        Send-IrisKey 34
        Test-IrisStatus 'input-status' '2/2  已选媒体  Iris 章节 #2.mka'
        if (Find-IrisNode 'input-play') { throw 'pending selection retained' }
        return Pause-IrisTrack
    }

    function Test-IrisRange($id, $expected, $write) {
        $script:stage = $id
        $node = Find-IrisNode $id
        if ($node.Current.ControlType -ne $types::Slider) { throw 'wrong slider' }
        $slider = $node.GetCurrentPattern($range)
        if ($slider.Current.IsReadOnly) { throw 'read-only slider' }
        if ($write) {
            Assert-IrisOwner $node
            $slider.SetValue($expected)
        }
        $null = Wait-Iris $id { [Math]::Abs($slider.Current.Value - $expected) -lt 0.05 }
        $v = $slider.Current
        Write-IrisNode $node ([string]::Format([cultureinfo]::InvariantCulture,
            '{0}/{1}/{2}', $v.Minimum, [Math]::Round($v.Value, 1), $v.Maximum))
    }

    function Open-IrisDialog($button) {
        Invoke-IrisButton $button
        return Get-IrisDialog
    }

    function Get-IrisDialog() {
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Window)
        $dialog = Wait-Iris 'dialog' {
            $nodes = $window.FindAll($scope, $condition)
            if ($nodes.Count -eq 1) { $nodes[0] }
        }
        foreach ($id in 'transport', 'position', 'volume', 'jump-time', 'open', 'screen',
                 'speed-options', 'subtitle-settings', 'audio-output-settings', 'audio-settings', 'mute', 'ab-loop-action', 'ab-loop',
                 'chapter-position', 'prev-chapter', 'next-chapter', 'input-status', 'input-play',
                 'input-previous', 'input-next', 'help-feedback', 'new-window', 'gallery', 'open-palette') {
            if (Find-IrisNode $id) { throw 'exposed background' }
        }
        Write-IrisNode $dialog 'background=hidden'
        return $dialog
    }

    function Test-IrisText($editor, $expected) {
        $script:stage = 'text'
        Assert-IrisOwner $editor
        $value = $editor.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
        $text = $editor.GetCurrentPattern([System.Windows.Automation.TextPattern]::Pattern)
        if ($value.Current.IsReadOnly) { throw 'read-only field' }
        Assert-IrisOwner $editor
        $value.SetValue($expected)
        $null = Wait-Iris 'text' {
            $value.Current.Value -ceq $expected -and $text.DocumentRange.GetText(-1) -ceq $expected
        }
        $selection = $text.GetSelection()
        $end = [System.Windows.Automation.Text.TextPatternRangeEndpoint]::End
        if (!$editor.Current.HasKeyboardFocus -or $selection.Length -ne 1 -or
            $selection[0].GetText(-1) -ne '' -or
            $selection[0].CompareEndpoints($end, $text.DocumentRange, $end) -ne 0) {
            throw 'missing caret'
        }
        [Console]::WriteLine(('{0} text {1}' -f $editor.Current.ProcessId, $value.Current.Value))
    }

    function Get-IrisReturn() {
        $button = Get-IrisFocus 'jump-time' '跳转到指定时间' $false
        foreach ($id in 'seek-field', 'jump-cancel', 'jump-accept') {
            if (Find-IrisNode $id) { throw 'retained dialog control' }
        }
        if ((Find-IrisNode 'transport').Current.Name -cne '播放') { throw 'unexpected playback' }
        return $button
    }

    $pause = Get-IrisFocus 'transport' '暂停' $true
    Invoke-IrisButton $pause
    $null = Get-IrisFocus 'transport' '播放' $false
    Test-IrisRange 'volume' 37 $true
    Test-IrisRange 'position' 1.5 $true

    $jump = Get-IrisFocus 'jump-time' '跳转到指定时间' $true
    $dialog = Open-IrisDialog $jump
    $editor = Get-IrisFocus 'seek-field' '跳转时间' $false $dialog
    $oldCancel = (Find-IrisNode 'jump-cancel' $dialog).GetCurrentPattern($invoke)
    Test-IrisText $editor '时间'
    Test-IrisText $editor '00:08'
    $accept = Get-IrisFocus 'jump-accept' '跳转' $true $dialog
    Invoke-IrisButton $accept
    $jump = Get-IrisReturn
    Test-IrisRange 'position' 8 $false

    $dialog = Open-IrisDialog $jump
    $editor = Get-IrisFocus 'seek-field' '跳转时间' $false $dialog
    Test-IrisRetired 'cancel' { $oldCancel.Invoke() }
    if ($m2) { Send-IrisKey 9 }
    $cancel = Get-IrisFocus 'jump-cancel' '取消' (!$m2) $dialog
    Invoke-IrisButton $cancel
    $null = Get-IrisReturn

    $play = Get-IrisFocus 'transport' '播放' $true
    Invoke-IrisButton $play
    $pause = Get-IrisFocus 'transport' '暂停' $false
    $clock = (Find-IrisNode 'position').GetCurrentPattern($range)
    $null = Wait-Iris 'resume' { $clock.Current.Value -gt 8.2 -and $pause.Current.Name -ceq '暂停' }
    [Console]::WriteLine(('{0} clock advanced' -f $player.Id))

    if ($m2) {
        # Stop before EOF, then distinguish slider, queue browsing and playback
        # shortcuts. They share the same arrow keys with different focus.
        Invoke-IrisButton $pause
        $null = Get-IrisFocus 'transport' '播放' $false
        Test-IrisVideo
        Test-IrisRange 'position' 1.5 $true
        $null = Get-IrisFocus 'open' '打开文件' $true
        $null = Get-IrisTab 'transport' '播放'
        $null = Get-IrisTab 'jump-time' '跳转到指定时间'
        $null = Get-IrisTab 'position' '播放进度'
        $null = Get-IrisTab 'ab-loop-action' '设置 A 点'
        $null = Get-IrisTab 'volume' '音量'
        Send-IrisKey 39
        Test-IrisRange 'volume' 42 $false
        Test-IrisRange 'position' 1.5 $false
        $null = Get-IrisTab 'speed-options' '播放速度设置'
        $null = Get-IrisTab 'subtitle-settings' '外挂字幕与同步'
        $null = Get-IrisTab 'audio-output-settings' '音频输出与音效'
        $null = Get-IrisTab 'audio-settings' '音轨与音画同步'

        # The audio panel owns Return and Escape. Enabling gain is explicit,
        # and removing it must bound both the reported maximum and the value.
        $on = '开启音量增益（上限 200%）'
        $off = '关闭音量增益（上限 100%）'
        Send-IrisKey 13
        $panel = Get-IrisDialog
        $null = Get-IrisFocus 'audio-option-0' $on $false $panel
        $oldClose = (Find-IrisNode 'audio-option-4' $panel).GetCurrentPattern($invoke)
        Send-IrisKey 13
        $null = Get-IrisFocus 'audio-option-0' $off $false $panel
        Send-IrisKey 27
        $null = Get-IrisFocus 'audio-settings' '音轨与音画同步' $false
        Test-IrisRange 'volume' 42 $false
        Test-IrisRange 'volume' 137 $true
        $null = Get-IrisFocus 'volume' '音量' $false
        $null = Get-IrisTab 'speed-options' '播放速度设置'
        $null = Get-IrisTab 'subtitle-settings' '外挂字幕与同步'
        $null = Get-IrisTab 'audio-output-settings' '音频输出与音效'
        $null = Get-IrisTab 'audio-settings' '音轨与音画同步'
        Send-IrisKey 13
        $panel = Get-IrisDialog
        $null = Get-IrisFocus 'audio-option-0' $off $false $panel
        Test-IrisRetired 'audio-close' { $oldClose.Invoke() }
        Send-IrisKey 13
        $null = Get-IrisFocus 'audio-option-0' $on $false $panel
        Send-IrisKey 27
        $null = Get-IrisFocus 'audio-settings' '音轨与音画同步' $false
        Test-IrisRange 'volume' 100 $false
        Test-IrisRange 'volume' 42 $true
        $null = Get-IrisFocus 'volume' '音量' $false
        $null = Get-IrisTab 'speed-options' '播放速度设置'
        $null = Get-IrisTab 'subtitle-settings' '外挂字幕与同步'
        $null = Get-IrisTab 'audio-output-settings' '音频输出与音效'
        $null = Get-IrisTab 'audio-settings' '音轨与音画同步'
        $mute = Get-IrisTab 'mute' '静音'
        Invoke-IrisButton $mute
        $mute = Get-IrisFocus 'mute' '取消静音' $false
        Test-IrisRange 'volume' 42 $false
        $null = Get-IrisTab 'screen' '全屏'
        $null = Get-IrisTab 'input-previous' '上一项'
        $null = Get-IrisTab 'input-next' '下一项'
        $null = Get-IrisTab 'help-feedback' '帮助与反馈'
        $null = Get-IrisTab 'new-window' '新建窗口'
        $null = Get-IrisTab 'gallery' '图库侧栏'
        $null = Get-IrisTab 'open-palette' '命令面板'
        $null = Get-IrisTab 'open' '打开文件'

        $null = Get-IrisFocus 'input-next' '下一项' $true
        Send-IrisKey 39
        Test-IrisStatus 'input-status' '2/2  待选媒体  Iris 章节 #2.mka'
        Test-IrisRange 'position' 1.5 $false
        $null = Get-IrisTab 'input-play' '播放'
        Send-IrisKey 37
        $null = Get-IrisFocus 'input-next' '下一项' $false
        Test-IrisVideo
        $oldTransport = (Find-IrisNode 'transport').GetCurrentPattern($invoke)
        $oldVolume = (Find-IrisNode 'volume').GetCurrentPattern($range)
        $oldMute = $mute.GetCurrentPattern($invoke)

        # Page Down replaces the load. The new controls have the same public
        # IDs. None of the retained patterns may operate on this replacement.
        $null = Open-IrisChapters
        Test-IrisRetired 'transport' { $oldTransport.Invoke() }
        Test-IrisRetired 'volume' { $oldVolume.SetValue(7) }
        Test-IrisRetired 'mute' { $oldMute.Invoke() }
        Test-IrisRange 'volume' 42 $false
        $mute = Get-IrisFocus 'mute' '取消静音' $true
        Invoke-IrisButton $mute
        $null = Get-IrisFocus 'mute' '静音' $false
        Test-IrisRange 'position' 1.5 $true
        Test-IrisStatus 'chapter-position' '第 1 章，共 3 章'
        $null = Get-IrisFocus 'position' '播放进度' $true
        $null = Get-IrisTab 'prev-chapter' '上一章节'
        $next = Get-IrisTab 'next-chapter' '下一章节'
        $null = Get-IrisTab 'ab-loop-action' '设置 A 点'
        $null = Get-IrisTab 'volume' '音量'
        Invoke-IrisButton $next
        Test-IrisStatus 'chapter-position' '第 2 章，共 3 章'
        Test-IrisRange 'position' 6 $false
        Invoke-IrisButton $next
        Test-IrisStatus 'chapter-position' '第 3 章，共 3 章'
        Test-IrisRange 'position' 12 $false
        $next = Find-IrisNode 'next-chapter'
        Write-IrisNode $next ('disabled=' + (!$next.Current.IsEnabled)) $true
        $prev = Get-IrisFocus 'prev-chapter' '上一章节' $true
        $mark = Get-IrisTab 'ab-loop-action' '设置 A 点'
        Invoke-IrisButton $prev
        Test-IrisStatus 'chapter-position' '第 2 章，共 3 章'
        Test-IrisRange 'position' 6 $false
        Invoke-IrisButton $mark
        $mark = Get-IrisFocus 'ab-loop-action' '设置 B 点' $false
        Test-IrisStatus 'ab-loop' '区间循环，A 00:06'
        $oldLoop = $mark.GetCurrentPattern($invoke)
        $oldChapter = (Find-IrisNode 'next-chapter').GetCurrentPattern($invoke)

        # Page Up returns to the chapterless video. Reopen the same MKA to
        # reject stale actions even when the chapter labels match again.
        Send-IrisKey 33
        Test-IrisVideo
        $null = Pause-IrisTrack
        Test-IrisRetired 'loop' { $oldLoop.Invoke() }
        Test-IrisStatus 'ab-loop' '区间循环，A-B 未设'
        Test-IrisRange 'volume' 42 $false
        $pause = Open-IrisChapters
        Test-IrisRetired 'chapter' { $oldChapter.Invoke() }
        Test-IrisStatus 'chapter-position' '第 1 章，共 3 章'
        Test-IrisStatus 'ab-loop' '区间循环，A-B 未设'
    }

    $stage = 'shutdown'
    Assert-IrisOwner $window
    if (!$player.CloseMainWindow() -or !$player.WaitForExit(7000)) { throw 'shutdown failed' }
    foreach ($node in $pause, $window) {
        try {
            $null = $node.GetCurrentPropertyValue($element::NameProperty)
            throw 'node still available'
        } catch [System.Windows.Automation.ElementNotAvailableException] {}
    }
    [Console]::WriteLine(('{0} nodes removed' -f $player.Id))
} catch {
    [Console]::Error.WriteLine(('UIA {0} line {1} {2}' -f $stage, $_.InvocationInfo.ScriptLineNumber,
        $_.Exception.GetBaseException().GetType().Name))
    exit 1
}
"""


LOCAL = r"""
    # A toggle replaces the palette tree. Only observe the new button.
    function Read-LocalRecording($label) {
        if ($privateMode) { throw 'unexpected private toggle' }
        $id = 'palette-local-recording'
        $match = [System.Windows.Automation.PropertyCondition]::new($element::AutomationIdProperty, $id)
        $button = Wait-Iris 'recording-remount' {
            $script:stage = 'recording-root'
            Assert-IrisOwner $window
            $nodes = $window.FindAll($scope, $match)
            if ($nodes.Count -gt 1) { throw 'ambiguous toggle' }
            if (!$nodes.Count) { $script:stage = 'recording-missing'; return }
            $script:stage = 'recording-owner'
            try {
                $node = $nodes[0]
                $owner = $node.Current.ProcessId
                if ($null -eq $owner) { $script:stage = 'recording-stale'; return }
                if ($owner -ne $player.Id) { throw 'wrong owner' }
                $script:stage = 'recording-label'
                if ($node.Current.Name -cne $label) { return }
                $script:stage = 'recording-focus'
                if (!$node.Current.HasKeyboardFocus) { return }
            } catch [System.Windows.Automation.ElementNotAvailableException] {
                $script:stage = 'recording-stale'
                return
            }
            $node
        }
        $script:stage = 'recording-bound'
        Assert-IrisOwner $button
        $info = $button.Current
        if ($info.AutomationId -cne $id -or $info.ControlType -ne $types::Button -or
            $info.Name -cne $label -or !$info.IsKeyboardFocusable -or !$info.IsEnabled -or
            !$info.HasKeyboardFocus) { throw 'wrong recording control' }
        $script:focused = $button
        Write-IrisNode $button 'focus=True'
    }

    function Invoke-LocalButton($button) {
        Assert-IrisOwner $button
        $id = $button.Current.AutomationId
        if (!$button.Current.HasKeyboardFocus -or
            $id -cnotin 'open-palette', 'palette-account', 'palette-local-recording', 'palette-feedback', 'palette-plugins' -or
            ($privateMode -and $id -ceq 'palette-local-recording')) { throw 'unexpected local action' }
        Invoke-IrisButton $button
    }

    function Open-LocalAccount($launcher) {
        Invoke-LocalButton $launcher
        $page = Get-ProfileDialog '命令面板'
        $account = Get-ProfileResult $page 'guest sync' 'palette-account' '账号与同步'
        Invoke-LocalButton $account
        return Get-ProfileDialog '账号与同步'
    }

    function Test-LocalNotice($page, $state, $filtered = $false) {
        $script:stage = 'account-notice'
        $summary = switch ($state) {
            'recording' { '本机诊断记录中，本窗口错误计数 0。' }
            'paused' { '本机诊断已暂停，本窗口错误计数 0。' }
            'private' { '本机诊断不记录。' }
        }
        $guest = if ($privateMode) { '隐私窗口不使用普通窗口的账号，也不会同步活动。你可以打开本地文件。' }
                 else { '访客可打开本地文件。Google、GitHub 登录、私库授权和云同步尚未启用。插件中心可查权限。WebDAV 仅支持确认后的匿名只读访问。' }
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Text)
        $found = 0
        Assert-IrisOwner $page
        foreach ($node in $page.FindAll($scope, $condition)) {
            Assert-IrisOwner $node
            $name = [string]$node.Current.Name
            if ($name -notmatch '本机诊断|使用统计|自动错误摘要') { continue }
            $lines = $name -split '\r?\n'
            if ($node.Current.IsKeyboardFocusable -or $lines.Count -ne 3 -or $lines[0] -cne $guest -or
                $lines[1] -cne '使用统计未启用。自动错误摘要未启用。' -or $lines[2] -cne $summary) {
                throw 'incorrect diagnostic notice'
            }
            $found++
        }
        if ($found -ne 1) { throw 'ambiguous account notice' }
        if ($filtered) {
            $query = (Find-IrisNode 'palette-search' $page).GetCurrentPattern($valuePattern).Current
            if ($query.Value -cne '本机诊断' -or (Find-IrisNode 'palette-feedback' $page)) { throw 'query lost' }
        } else {
            foreach ($id in 'palette-plugins', 'palette-sources', 'palette-local-recording') {
                if ([bool](Find-IrisNode $id $page) -eq $privateMode) { throw 'wrong local authority' }
            }
        }
        [Console]::WriteLine(('{0} local {1}' -f $player.Id, $state))
    }

    function Close-LocalAccount() {
        Send-IrisKey 27
        $page = Get-ProfileDialog '命令面板'
        $null = Get-IrisFocus 'palette-account' '账号与同步' $false $page
        $query = (Find-IrisNode 'palette-search' $page).GetCurrentPattern($valuePattern).Current
        if ($query.Value -cne 'guest sync' -or (Find-IrisNode 'palette-local-recording')) { throw 'wrong return' }
        Send-IrisKey 27
        return Get-ProfileReturn
    }

    function Test-LocalButtons($page, $expected) {
        Assert-IrisOwner $page
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Button)
        $ids = foreach ($button in $page.FindAll($scope, $condition)) {
            Assert-IrisOwner $button
            $info = $button.Current
            if (!$info.IsKeyboardFocusable -or !$info.IsEnabled -or !$info.Name) { throw 'invalid action' }
            $info.AutomationId
        }
        if (($ids -join ' ') -cne $expected) { throw 'unexpected actions' }
    }

    function Invoke-BundleButton($button) {
        Assert-IrisOwner $button
        $info = $button.Current
        if ($privateMode -or !$info.HasKeyboardFocus -or
            !(($info.AutomationId -ceq 'plugins-bundle-inspect' -and $info.Name -ceq $bundleLabel) -or
              ($info.AutomationId -ceq 'plugins-refresh' -and $info.Name -ceq '返回插件列表'))) {
            throw 'unexpected inspection action'
        }
        Invoke-IrisButton $button
    }

    function Read-LocalBundle($list, $id, $version, $permissions, $archive, $content) {
        $focusedId = [System.Windows.Automation.PropertyCondition]::new($element::HasKeyboardFocusProperty, $true)
        $row = Wait-Iris 'bundle-focus' {
            Assert-IrisOwner $list
            $items = $list.FindAll($scope, $focusedId)
            if ($items.Count -gt 1) { throw 'ambiguous bundle focus' }
            if ($items.Count -eq 1) {
                Assert-IrisOwner $items[0]
                $info = $items[0].Current
                if (!$info.IsOffscreen -and $info.Name.StartsWith($id + ' ', [StringComparison]::Ordinal)) {
                    $items[0]
                }
            }
        }
        Assert-IrisOwner $row
        $info = $row.Current
        $expected = "$id · 版本 $version · API 0.0.9 播放器随附 · 包和内容摘要均与索引一致 " +
            '发行核验 · 缺少匹配的官方签名审批，拒绝安装 仅查本机记录，未联网查询最新撤销状态。 ' +
            "本资料 · 未安装此包，未授权，未运行 声明权限 · $permissions 包 SHA-256 · $archive 内容 SHA-256 · $content"
        $action = $null
        if ($info.ControlType -ne $types::Group -or !$info.HasKeyboardFocus -or !$info.IsKeyboardFocusable -or
            !$info.IsEnabled -or $row.TryGetCurrentPattern($invoke, [ref]$action) -or
            ($info.Name -creplace '\s+', ' ') -cne $expected) { throw 'unexpected bundle details' }
        $script:focused = $row
        # Emit only the fixed public identity after verifying the entire label.
        [Console]::WriteLine(('{0} bundle {1} {2} {3} focus={4} approval=missing install=denied grants=none running=no' -f
            $info.ProcessId, $id, $version, $info.ControlType.ProgrammaticName, $info.HasKeyboardFocus))
    }

    function Test-LocalBundles($inventory) {
        $bundleLabel = '核验随附包，查看来源和权限状态，不安装或运行插件'
        $actions = 'plugins-browse plugins-examples plugins-refresh plugins-close plugins-offline-open plugins-bundle-inspect'
        Test-LocalButtons $inventory $actions
        $button = Get-IrisTab 'plugins-bundle-inspect' $bundleLabel
        Invoke-BundleButton $button
        $page = Get-ProfileDialog '随附包核验'
        Test-LocalButtons $page 'plugins-refresh plugins-close'
        $list = Wait-Iris 'bundle-list' { Find-IrisNode 'plugins-bundle-list' $page }
        if ($list.Current.ControlType -ne $types::Group) { throw 'wrong bundle list' }
        Read-LocalBundle $list 'iris.guides' '0.0.7' '叠加画面、显示状态项、显示侧栏、发送通知' '130781f47abda859 0c5661e030d3a5bf b66bb3dcb86412d1 4175a6e98a2b78aa' 'f34bc9daf9a762fa 2f37ddac02cd62c8 717d3bb106b1e6c3 618b668d8260e058'
        Send-IrisKey 9
        Read-LocalBundle $list 'iris.webdav' '0.0.13' '提供媒体来源、发送 HTTP 请求、使用凭据存储、显示对话框、发送通知' '3934fadbc5e397c2 60788dce5ae7eaea c2ae5deb12b12c6d 34024ce77ab77249' '0e12c4de5631b4ae 30857c183b6c74f2 1a42723a4473ce4a 8941c34fcd1099b6'
        $back = Get-IrisTab 'plugins-refresh' '返回插件列表'
        Invoke-BundleButton $back
        $page = Get-ProfileDialog '插件中心'
        Test-LocalButtons $page $actions
        $null = Get-IrisFocus 'plugins-bundle-inspect' $bundleLabel $false $page
        if (Find-IrisNode 'plugins-bundle-list') { throw 'retained bundle result' }
        Test-IrisRetired 'bundle-list' { $null = $list.GetCurrentPropertyValue($element::NameProperty) }
    }

    $valuePattern = [System.Windows.Automation.ValuePattern]::Pattern
    $pause = Pause-IrisTrack
    if ($privateMode) { Test-IrisStatus 'launch-mode' '隐私窗口（实验）' }
    elseif (Find-IrisNode 'launch-mode') { throw 'wrong launch mode' }
    $launcher = Get-IrisFocus 'open-palette' '命令面板' $true
    $page = Open-LocalAccount $launcher
    if ($privateMode) {
        Test-LocalNotice $page 'private'
    } else {
        # The toggle remounts the palette. Check natural focus, then close
        # both pages and reopen to distinguish the real state from a label.
        $stop = '暂停本窗口的错误计数'
        $start = '恢复本窗口的错误计数'
        Test-LocalNotice $page 'recording'
        $old = Get-ProfileResult $page '本机诊断' 'palette-local-recording' $stop
        Invoke-LocalButton $old
        Read-LocalRecording $start
        $page = Get-ProfileDialog '账号与同步'
        Test-LocalNotice $page 'paused' $true
        $launcher = Close-LocalAccount
        $page = Open-LocalAccount $launcher
        Test-LocalNotice $page 'paused'
        $resume = Get-ProfileResult $page '本机诊断' 'palette-local-recording' $start
        Invoke-LocalButton $resume
        Read-LocalRecording $stop
        $page = Get-ProfileDialog '账号与同步'
        Test-LocalNotice $page 'recording' $true
        Test-IrisRetired 'pause-recording' { $null = $old.GetCurrentPropertyValue($element::NameProperty) }
        $launcher = Close-LocalAccount
        $page = Open-LocalAccount $launcher
        Test-LocalNotice $page 'recording'
    }

    # Account and Help enter the same editor, but must return to different
    # launchers. Only inspect the empty draft here. No save or copy action.
    $feedback = Get-ProfileResult $page '离线反馈' 'palette-feedback' '离线反馈'
    Invoke-LocalButton $feedback
    $page = Get-ProfileDialog '帮助与离线反馈'
    $field = Wait-Iris 'empty-feedback' {
        if (Find-IrisNode 'feedback-stop' $page) { return }
        $editor = Find-IrisNode 'feedback-field' $page
        if ($editor -and $editor.Current.HasKeyboardFocus) { $editor }
    }
    $value = $field.GetCurrentPattern($valuePattern).Current
    if ($page.Current.AutomationId -cne 'feedback-dialog' -or $field.Current.ControlType -ne $types::Edit -or
        $field.Current.Name -cne '反馈内容' -or !$field.Current.IsKeyboardFocusable -or
        $value.IsReadOnly -or $value.Value -cne '' -or (Find-IrisNode 'palette-search')) { throw 'wrong feedback' }
    $script:focused = $field
    Write-IrisNode $field ('focus=' + $field.Current.HasKeyboardFocus)
    Test-LocalButtons $page 'feedback-cancel feedback-help feedback-pick feedback-errors feedback-preview'
    [Console]::WriteLine(('{0} local empty feedback' -f $player.Id))
    Send-IrisKey 27
    $launcher = Get-ProfileReturn
    if ((Find-IrisNode 'feedback-dialog') -or (Find-IrisNode 'feedback-field')) { throw 'feedback still present' }
    Test-IrisRetired 'account-feedback' { $null = $field.GetCurrentPropertyValue($element::NameProperty) }

    # Private windows have only the read-only command-palette route. The
    # ordinary launch must expose package review, never a preapproved install.
    if ($privateMode) {
        Invoke-LocalButton $launcher
        $page = Get-ProfileDialog '命令面板'
    } else {
        $page = Open-LocalAccount $launcher
        Test-LocalNotice $page 'recording'
    }
    $plugins = Get-ProfileResult $page '插件中心' 'palette-plugins' '插件中心'
    Invoke-LocalButton $plugins
    $null = Test-ProfilePluginPage ''
    $null = Get-IrisTab 'plugins-close' '关闭插件中心'
    # The native title bar can expose its own buttons. Count actions only
    # inside the one remaining modal dialog, never across the entire HWND.
    $inventory = Get-ProfileDialog '插件中心'
    if ($privateMode) {
        Test-LocalButtons $inventory 'plugins-refresh plugins-close'
        [Console]::WriteLine(('{0} local private inventory' -f $player.Id))
    } else {
        $null = Get-IrisTab 'plugins-offline-open' '选择离线插件包，核验独立签名审批后再确认安装或更新'
        Test-LocalBundles $inventory
        [Console]::WriteLine(('{0} local offline inventory' -f $player.Id))
    }
    Send-IrisKey 27
    $null = Get-ProfileReturn
    $pause = Get-IrisFocus 'transport' '播放' $true
"""


def local_helper(*, private):
    # The profile probe already derives its helper from UIA. Reuse just its
    # read-only dialog, search and inventory checks, not its profile scenario.
    if __package__:
        from . import probe_profile_uia as profile
    else:
        import probe_profile_uia as profile
    helper = profile.helper()
    if helper.count(profile.PROFILE) != 1:
        raise RuntimeError("unrecognized profile helper")

    def functions(begin, end):
        marker, stop = "    function " + begin, "    function " + end
        if profile.PROFILE.count(marker) != 1 or profile.PROFILE.count(stop) != 1:
            raise RuntimeError("unrecognized profile functions")
        body, separator, _ = profile.PROFILE.partition(marker)[2].partition(stop)
        if not separator:
            raise RuntimeError("misordered profile functions")
        return marker + body

    checks = functions("Get-ProfileDialog", "Test-ProfileSettings")
    checks += functions("Test-ProfilePluginPage", "Test-ProfilePlugins")
    mode = "$privateMode = " + ("$true" if private else "$false")
    return helper.replace(profile.PROFILE, checks + mode + LOCAL)


# Only the opt-in shortcuts probe can post mouse input. Match the viewport
# center of the self-started, unchanged foreground client before every edge.
# Neither the system pointer nor the desktop input queue is a target.
CLICK_API = r"""
[StructLayout(LayoutKind.Sequential)]
struct Client { public int left, top, right, bottom; }
[DllImport("user32.dll")] static extern bool GetClientRect(IntPtr hwnd, out Client rect);

static bool SameClient(IntPtr hwnd, int pid, Client rect) {
    Client current;
    return Active(hwnd, pid) && GetClientRect(hwnd, out current) && current.Equals(rect) && Active(hwnd, pid);
}
public static bool ClickStage(IntPtr hwnd, int pid, int clicks) {
    Client rect;
    if ((clicks != 1 && clicks != 2) || !Active(hwnd, pid) || !GetClientRect(hwnd, out rect)
        || rect.left != 0 || rect.top != 0 || rect.right < 480 || rect.bottom < 320
        || rect.right > 16384 || rect.bottom > 16384) return false;
    // Separate the two trials spatially, so the single click does not become
    // part of the double click even on a system with a long click timeout.
    int x = rect.right / 2 + (clicks == 1 ? -32 : 32);
    IntPtr xy = (IntPtr)((rect.bottom / 2 << 16) | x);
    if (!SameClient(hwnd, pid, rect) || !PostMessageW(hwnd, 0x0200, IntPtr.Zero, xy)) return false;
    for (int i = 0; i < clicks; ++i) {
        if (!SameClient(hwnd, pid, rect) || !PostMessageW(hwnd, 0x0201, (IntPtr)1, xy)
            || !SameClient(hwnd, pid, rect) || !PostMessageW(hwnd, 0x0202, IntPtr.Zero, xy)) return false;
    }
    return true;
}
"""


SHORTCUT_COMMON = r"""
    $script:phase = 'start'
    if (!$m2 -or $player.SessionId -eq 0) { throw 'not interactive' }
    $privateMode = $false
    $valuePattern = [System.Windows.Automation.ValuePattern]::Pattern

    function Stop-Clip {
        $button = Get-IrisFocus 'transport' '暂停' $true
        Invoke-IrisButton $button
        $null = Get-IrisFocus 'transport' '播放' $false
    }

    function Test-Advancing {
        $null = Wait-Iris 'advancing' {
            $play = Find-IrisNode 'transport'
            $track = Find-IrisNode 'position'
            if ($play -and $track -and $play.Current.Name -ceq '暂停') {
                $clock = $track.GetCurrentPattern($range).Current
                $clock.Maximum -eq 10 -and $clock.Value -gt 2.2 -and $clock.Value -lt 6
            }
        }
        [Console]::WriteLine(('{0} shortcut advanced' -f $player.Id))
        Stop-Clip
        Test-IrisRange 'position' 7 $true
    }

    function Open-KeyPage($query, $id, $label) {
        $button = Get-IrisFocus 'open-palette' '命令面板' $true
        Invoke-IrisButton $button
        $page = Get-ProfileDialog '命令面板'
        $row = Get-ProfileResult $page $query $id $label
        Invoke-IrisButton $row
        return Get-ProfileDialog $label
    }

    function Close-KeyPage($id, $label) {
        Send-IrisKey 27
        $page = Get-ProfileDialog '命令面板'
        $null = Get-IrisFocus $id $label $false $page
        Send-IrisKey 27
        $null = Get-ProfileReturn
    }

    function Enter-Binding($page, $query, $id, $label, $title) {
        $row = Get-ProfileResult $page $query $id $label
        Invoke-IrisButton $row
        return Get-ProfileDialog $title
    }

    function Exit-Binding($id, $label) {
        Send-IrisKey 27
        $page = Get-ProfileDialog '视频快捷键'
        $null = Get-IrisFocus $id $label $false $page
        Close-KeyPage 'palette-row-0' '视频快捷键'
    }

    function Read-KeyReview($title, [string[]]$expected) {
        $page = Get-ProfileDialog $title
        $doc = Wait-Iris 'key-review' {
            $item = Find-IrisNode 'palette-review' $page
            if ($item -and $item.Current.HasKeyboardFocus) { $item }
        }
        if ($doc.Current.ControlType -ne $types::Document -or !$doc.Current.IsKeyboardFocusable -or
            $doc.Current.Name -cne $title -or (Find-IrisNode 'palette-search')) { throw 'wrong document' }
        $value = $doc.GetCurrentPattern($valuePattern).Current
        $lines = $value.Value -split '\r?\n'
        if (!$value.IsReadOnly -or $value.Value.Length -gt 2048) { throw 'unsafe review' }
        if ($lines.Count -ne $expected.Count) { throw 'unexpected change' }
        for ($i = 0; $i -lt $expected.Count; $i++) {
            $script:stage = 'review-line-' + $i
            if (![string]::Equals($lines[$i], $expected[$i], [StringComparison]::Ordinal)) {
                throw 'wrong review line'
            }
        }
        Write-IrisNode $doc ('focus=' + $doc.Current.HasKeyboardFocus)
        $script:focused = $doc
        return $page
    }

    function Commit-KeyReview($page) {
        $null = Get-IrisTab 'palette-cancel' '取消'
        $apply = Get-IrisTab 'palette-apply' '确认应用'
        if (!(Find-IrisNode 'palette-apply' $page).Current.HasKeyboardFocus) { throw 'wrong apply' }
        Invoke-IrisButton $apply
    }

    Stop-Clip
    if ((Find-IrisNode 'launch-mode') -or (Find-IrisNode 'input-status')) { throw 'unexpected startup' }
    Test-IrisRange 'position' 7 $true
"""


SHORTCUT_ACTIONS = r"""
    function Click-Stage($count) {
        $script:stage = 'click-stage'
        Assert-IrisOwner $window
        $play = Find-IrisNode 'transport'
        $clock = Find-IrisNode 'position'
        if (!$play -or !$clock -or $play.Current.Name -cne '播放' -or
            $play.Current.ControlType -ne $types::Button -or $clock.Current.ControlType -ne $types::Slider -or
            (Find-IrisNode 'palette-review') -or (Find-IrisNode 'palette-search') -or
            (Find-IrisNode 'launch-mode') -or (Find-IrisNode 'input-status')) { throw 'not on clip' }
        Assert-IrisOwner $play
        if (![IrisProbe.Window]::ClickStage($handle, $player.Id, $count)) { throw 'lost client' }
    }

    $script:phase = 'conflict'
    $editor = '视频 · 播放 / 暂停'
    $keys = Open-KeyPage 'video shortcuts' 'palette-row-0' '视频快捷键'
    $entry = Enter-Binding $keys 'toggle_pause space' 'binding-toggle_pause' '播放 / 暂停' $editor
    $record = Get-ProfileResult $entry '录制主快捷键' 'palette-row-0' '录制主快捷键'
    Invoke-IrisButton $record
    $null = Read-KeyReview '录制快捷键' @('按下要用于「播放 / 暂停」的组合键。Tab 和 F6 用于切换焦点，Esc 取消。')
    Send-IrisKey 37
    $review = Read-KeyReview '预览快捷键更改' @(
        '方案  Iris → Iris   ·   1 项冲突',
        '视频 · 快退    left    由「播放 / 暂停」使用',
        '视频 · 播放 / 暂停    Space → ←',
        '视频 · 快退    ← → 无')
    $old = (Find-IrisNode 'palette-apply' $review).GetCurrentPattern($invoke)
    $cancel = Get-IrisTab 'palette-cancel' '取消'
    Invoke-IrisButton $cancel
    $entry = Get-ProfileDialog $editor
    $null = Get-IrisFocus 'palette-row-0' '录制主快捷键' $false $entry
    Test-IrisRetired 'conflict' { $old.Invoke() }
    Exit-Binding 'binding-toggle_pause' '播放 / 暂停'
    Send-IrisKey 37
    Test-IrisRange 'position' 2 $false

    $script:phase = 'single'
    $single = '视频 · 单击画面'
    $keys = Open-KeyPage 'video shortcuts' 'palette-row-0' '视频快捷键'
    $entry = Enter-Binding $keys '单击' 'gesture-single_click_pause' $single $single
    $row = Get-ProfileResult $entry '清除此手势' 'gesture-clear' '清除此手势'
    Invoke-IrisButton $row
    $review = Read-KeyReview '预览快捷键更改' @(
        '方案  Iris → Iris   ·   0 项冲突', '视频 · 单击画面    播放或暂停 → 未设置')
    Commit-KeyReview $review
    $entry = Get-ProfileDialog $single
    # Clearing removes the action itself, so focus returns to search.
    $row = Get-ProfileResult $entry '播放或暂停' 'gesture-assign-toggle_playback' '播放或暂停'
    Invoke-IrisButton $row
    $review = Read-KeyReview '预览快捷键更改' @(
        '方案  Iris → Iris   ·   0 项冲突', '视频 · 单击画面    未设置 → 播放或暂停')
    Commit-KeyReview $review
    $entry = Get-ProfileDialog $single
    $null = Get-IrisFocus 'gesture-assign-toggle_playback' '播放或暂停' $false $entry
    Exit-Binding 'gesture-single_click_pause' $single

    # The old theme filter stops matching. The same editor must receive focus
    # before it can find the newly selected theme through the real hint.
    $script:phase = 'theme'
    $theme = Open-KeyPage 'appearance' 'palette-appearance' '外观'
    $row = Get-ProfileResult $theme '主题 石墨模块' 'appearance-theme' '主题'
    Invoke-IrisButton $row
    $null = Get-ProfileResult $theme '主题 OLED' 'appearance-theme' '主题'
    Close-KeyPage 'palette-appearance' '外观'

    $double = '视频 · 双击画面'
    foreach ($apply in $false, $true) {
        $script:phase = if ($apply) { 'double' } else { 'cancel' }
        $keys = Open-KeyPage 'video shortcuts' 'palette-row-0' '视频快捷键'
        $entry = Enter-Binding $keys '双击' 'gesture-video_double_click' $double $double
        $row = Get-ProfileResult $entry '打开命令面板' 'gesture-assign-open_palette' '打开命令面板'
        Invoke-IrisButton $row
        $review = Read-KeyReview '预览快捷键更改' @(
            '方案  Iris → Iris   ·   1 项冲突',
            '视频 · 双击画面    切换全屏 → 打开命令面板（替换原手势）')
        if ($apply) {
            Commit-KeyReview $review
        } else {
            $former = (Find-IrisNode 'palette-apply' $review).GetCurrentPattern($invoke)
            Send-IrisKey 27
        }
        $entry = Get-ProfileDialog $double
        $null = Get-IrisFocus 'gesture-assign-open_palette' '打开命令面板' $false $entry
        if (!$apply) { Test-IrisRetired 'gesture' { $former.Invoke() } }
        Exit-Binding 'gesture-video_double_click' $double
        if (!$apply) {
            $script:phase = 'click'
            Test-IrisRange 'position' 2 $false
            Click-Stage 1
            Test-Advancing
        }
    }

    $script:phase = 'pair'
    Click-Stage 2
    $page = Get-ProfileDialog '命令面板'
    $null = Get-ProfileSearch $page
    Send-IrisKey 27
    $pause = Get-IrisFocus 'transport' '播放' $true
    Test-IrisRange 'position' 7 $false
"""


SHORTCUT_FILE = ('{"scheme":"iris_default","scope":"video","overrides":{"toggle_pause":"left"},'
                 '"gestures":{"video":{"middle_click":"toggle_mute"}}}')


IMPORT_GUARD = r"""
    function Assert-Keymap {
        $script:stage = 'keymap-input'
        if ([Environment]::CurrentDirectory -ine $env:TEMP -or $env:TEMP -ine $env:USERPROFILE -or
            [IO.Path]::GetFileName($env:TEMP) -cnotmatch '^iris-uia-[a-z0-9_]+$' -or
            $fixture -cne [IO.Path]::Combine($env:TEMP,'keys','video.json') -or
            $fixture -cnotmatch '^[A-Za-z]:\\' -or $fixture.Contains('%') -or
            [IO.DriveInfo]::new([IO.Path]::GetPathRoot($fixture)).DriveType.ToString() -cne 'Fixed') {
            throw 'unexpected fixture'
        }
        $file = [IO.FileInfo]::new($fixture)
        for ($dir = $file.Directory; $dir; $dir = $dir.Parent) {
            if (!$dir.Exists -or ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'unsafe folder' }
        }
        $expected = '__IRIS_KEY_FILE__'
        if ([IO.Directory]::GetFileSystemEntries($file.DirectoryName).Length -ne 1 -or
            !$file.Exists -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            $file.Length -ne $expected.Length -or
            ![string]::Equals([Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($fixture)), $expected)) {
            throw 'wrong keymap'
        }
    }
"""


# A folder dialog uses edt1 (1152). A file dialog can put the filename in
# cmb13 (1148). Check the full native chain or the combo's own edit.
# The child ID alone can also identify an unrelated search edit.
KEYMAP_FIELD = r"""
    [DllImport("user32.dll")] static extern IntPtr GetParent(IntPtr hwnd);
    [StructLayout(LayoutKind.Sequential)]
    struct ComboInfo {
        public int size, left, top, right, bottom, x1, y1, x2, y2, state;
        public IntPtr combo, item, list;
    }
    [DllImport("user32.dll")] static extern bool GetComboBoxInfo(IntPtr hwnd, ref ComboInfo data);

    bool FileNameEdit(IntPtr child) {
        if (Control(child, 1152, "Edit")) return true;
        if (!Ours(child, pid) || !IsChild(popup, child) || !IsWindowVisible(child)
            || !IsWindowEnabled(child) || !Kind(child, "Edit")) return false;
        IntPtr combo = GetParent(child);
        if (!Control(combo, 1148, "ComboBox")) return false;
        // Explorer's ComboBoxEx32 can own a separate edit. On this path
        // the edit, its parent and its grandparent must all be cmb13.
        if (GetDlgCtrlID(child) == 1148)
            return Control(GetParent(combo), 1148, "ComboBoxEx32");
        var data = new ComboInfo();
        data.size = Marshal.SizeOf(data);
        return GetComboBoxInfo(combo, ref data) && data.combo == combo && data.item == child;
    }

    public int EditId { get { return GetDlgCtrlID(edit); } }

    public int FocusPart(IntPtr hwnd) {
        if (hwnd == IntPtr.Zero || EditId != 1148 || !Focused() || !FileNameEdit(edit)) return 0;
        IntPtr combo = GetParent(edit);
        return hwnd == edit ? 1 : hwnd == combo ? 2 : hwnd == GetParent(combo) ? 4 : 0;
    }
"""


# Explorer can report keyboard focus on all three native Pane proxies at
# once. Accept each handle exactly once, in any order, and only return the
# actual edit to Read-FolderField's ordinary proxy and read-back checks.
KEYMAP_PEERS = r"""
        if ($picker.EditId -eq 1148) {
            if ($peers.Count -ne 3) { throw 'wrong focus count' }
            $entry = $null
            $bits = 0
            foreach ($peer in $peers) {
                $v = $peer.Current
                $hw = [IntPtr]$v.NativeWindowHandle
                $part = $picker.FocusPart($hw)
                if (!$part -or ($bits -band $part) -or $v.ProcessId -ne $player.Id -or
                    $v.ControlType -ne $types::Pane -or $v.AutomationId -cne '1148' -or
                    $v.IsKeyboardFocusable -or !$v.HasKeyboardFocus -or !$v.IsEnabled -or $v.IsOffscreen -or
                    ![System.Windows.Automation.Automation]::Compare($peer, $element::FromHandle($hw))) {
                    throw 'wrong focus chain'
                }
                $bits = $bits -bor $part
                if ($part -eq 1) { $entry = $peer }
            }
            if ($bits -ne 7 -or !$entry -or !$picker.Focused()) { throw 'incomplete focus chain' }
        } else {
            __IRIS_SINGLE_PEER__
        }
"""


def _keymap_api(api):
    discovery = 'Control(child, 1152, "Edit")'
    confirm = 'Control(field, 1152, "Edit")'
    start = '    public string Check() {'
    if any(api.count(token) != 1 for token in (discovery, confirm, start, 'if (field != IntPtr.Zero) invalid = true;',
                                              'ok != button || field != edit', 'GetDlgCtrlID(child) == id')):
        raise RuntimeError("unrecognized picker field proof")
    return (api.replace(discovery, "FileNameEdit(child)").replace(confirm, "FileNameEdit(field)")
            .replace(start, KEYMAP_FIELD + start))


# Keep the library probe's ownership, focus, read-back and confirmation
# checks. Never fall back to a title, desktop search or first Edit.
def _import_picker(api, picker):
    guards = ("Ours(main, pid)", "Active(popup, pid)", "GetWindow(popup, 4) == main",
              "GetLastActivePopup(main) == popup", "!IsWindowEnabled(main)", 'Kind(popup, "#32770")',
              "Ours(child, pid)", "IsChild(popup, child)", "EqualsText(ok, prompt)",
              "Modified() && Matches(path)", "data.focus == edit", "GetLastActivePopup(main) == main")
    start, end = "    function Assert-Picker($part)", "    function Add-Album {"
    wait = "        $script:seen = $null\n        $pinned = Wait-Iris"
    closed = "        [Console]::WriteLine(('{0} folder owned verified' -f $player.Id))"
    if (any(token not in api for token in guards)
            or any(picker.count(key) != 1 for key in (start, end, wait, closed, "将此文件夹的媒体加入资料库"))
            or not picker.index(start) < picker.index(end) < picker.index(wait) < picker.index(closed)):
        raise RuntimeError("shortcut import requires the owner-pinned library picker")
    checks = picker[picker.index(start):picker.index(end)]
    pane_id = "$info.AutomationId -cne '1152'"
    single = "if ($peers.Count -ne 1) { throw 'ambiguous focus' }\n        $entry = $peers[0]"
    if any(checks.count(key) != 1 for key in (pane_id, single,
                                             "[long]$info.NativeWindowHandle -ne $picker.Edit.ToInt64()",
                                             "Compare($entry, $element::FromHandle($picker.Edit))")):
        raise RuntimeError("unrecognized picker proxy proof")
    checks = checks.replace(pane_id, "$info.AutomationId -cne [string]$picker.EditId")
    checks = checks.replace(single, KEYMAP_PEERS.replace("__IRIS_SINGLE_PEER__", single))
    selection = picker[picker.index(wait):picker.index(closed)]
    for key in ("$picker.Same($prior.controls)", "Read-FolderField 'pre'", "Read-FolderField 'post'",
                "$picker.Write($album)", "$picker.Accept($album)", "$picker.Closed()", "Assert-IrisOwner $window"):
        if selection.count(key) != 1:
            raise RuntimeError("unrecognized picker proof")
    if selection.count("Assert-Album") != 2:
        raise RuntimeError("unrecognized picker fixture checks")
    owned = (checks + "    function Pick-Keymap {\n" + selection + "    }\n")
    return (IMPORT_GUARD.replace("__IRIS_KEY_FILE__", SHORTCUT_FILE)
            + owned.replace("将此文件夹的媒体加入资料库", "预览导入")
            .replace("Assert-Album", "Assert-Keymap").replace("$album", "$fixture"))


IMPORT_ACTIONS = r"""
    $fixture = [IO.Path]::Combine($env:TEMP,'keys','video.json')
    function Select-Keymap($keys, $title) {
        $row = Get-ProfileResult $keys '导入快捷键' 'palette-row-0' '导入快捷键…'
        Assert-Keymap
        Assert-IrisOwner $keys
        Assert-IrisOwner $row
        if (!$row.Current.HasKeyboardFocus -or $row.Current.Name -cne '导入快捷键…' -or
            $title -cnotin '音频快捷键','视频快捷键' -or $keys.Current.Name -cne $title) { throw 'wrong target' }
        Invoke-IrisButton $row
        Pick-Keymap
        Assert-Keymap
        [Console]::WriteLine(('{0} keymap picked {1}' -f $player.Id, $title))
    }

    Assert-Keymap
    $fileLock = [IO.File]::Open($fixture, 'Open', 'Read', 'Read')
    try {
        $script:phase = 'audio'
        $keys = Open-KeyPage 'audio shortcuts' 'palette-row-0' '音频快捷键'
        Select-Keymap $keys '音频快捷键'
        $keys = Get-ProfileDialog '音频快捷键'
        $null = Get-IrisFocus 'palette-row-0' '导入快捷键…' $false $keys
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::AutomationIdProperty,'palette-status')
        $null = Wait-Iris 'scope-rejected' {
            Assert-IrisOwner $keys
            if ((Find-IrisNode 'palette-review') -or (Find-IrisNode 'palette-apply')) { throw 'unexpected preview' }
            $statuses = $keys.FindAll($scope, $condition)
            if ($statuses.Count -gt 1) { throw 'extra status' }
            if ($statuses.Count -eq 1) {
                Assert-IrisOwner $statuses[0]
                if ($statuses[0].Current.ControlType -ne $types::StatusBar) { throw 'wrong role' }
                $statuses[0].Current.Name -ceq '方案或内容类别不匹配。请使用同一方案，在对应类别下导入或导出。'
            }
        }
        [Console]::WriteLine(('{0} wrong category rejected' -f $player.Id))
        Close-KeyPage 'palette-row-0' '音频快捷键'

        $script:phase = 'video'
        $keys = Open-KeyPage 'video shortcuts' 'palette-row-0' '视频快捷键'
        Select-Keymap $keys '视频快捷键'
        $review = Read-KeyReview '预览导入' @(
            '导入将替换视频快捷键和手势。',
            '方案  Iris → Iris   ·   3 项冲突',
            '视频 · 鼠标中键    切换全屏 → 切换静音（替换原手势）',
            '视频 · 鼠标侧键    上一个或下一个媒体 → 未设置',
            '视频 · 鼠标滚轮    调节音量 → 未设置',
            '视频 · Ctrl / ⌘ + 滚轮    缩放画面 → 未设置',
            '视频 · Shift + 滚轮    快退或快进 → 未设置',
            '视频 · 单击画面    播放或暂停 → 未设置',
            '视频 · 双击画面    切换全屏 → 未设置',
            '视频 · 显示或隐藏目录    tab    系统或界面保留',
            '视频 · 快退    left    由「播放 / 暂停」使用',
            '视频 · 播放 / 暂停    Space → ←',
            '视频 · 快退    ← → 无')
    } finally { $fileLock.Dispose() }
    Commit-KeyReview $review
    $keys = Get-ProfileDialog '视频快捷键'
    $null = Get-IrisFocus 'palette-row-0' '导入快捷键…' $false $keys
    Close-KeyPage 'palette-row-0' '视频快捷键'

    $script:phase = 'neighbor'
    $audio = Open-KeyPage 'audio shortcuts' 'palette-row-0' '音频快捷键'
    $null = Get-ProfileResult $audio 'toggle_pause space' 'binding-toggle_pause' '播放 / 暂停'
    Close-KeyPage 'palette-row-0' '音频快捷键'
    Test-IrisRange 'position' 2 $true
    $null = Get-IrisFocus 'transport' '播放' $true
    Send-IrisKey 37
    Test-Advancing

    $keys = Open-KeyPage 'video shortcuts' 'palette-row-0' '视频快捷键'
    $script:phase = 'reset'
    $entry = Enter-Binding $keys 'toggle_pause ←' 'binding-toggle_pause' '播放 / 暂停' '视频 · 播放 / 暂停'
    $row = Get-ProfileResult $entry '恢复此项默认键位' 'palette-row-0' '恢复此项默认键位'
    Invoke-IrisButton $row
    $review = Read-KeyReview '预览快捷键更改' @(
        '方案  Iris → Iris   ·   0 项冲突',
        '视频 · 播放 / 暂停    ← → Space',
        '视频 · 快退    无 → ←')
    Commit-KeyReview $review
    $entry = Get-ProfileDialog '视频 · 播放 / 暂停'
    $null = Get-IrisFocus 'palette-row-0' '恢复此项默认键位' $false $entry
    # The previous filter looked for the old arrow. It no longer matches.
    Send-IrisKey 27
    $keys = Get-ProfileDialog '视频快捷键'
    $null = Get-ProfileResult $keys '中键 切换静音' 'gesture-middle_click' '视频 · 鼠标中键'
    Close-KeyPage 'palette-row-0' '视频快捷键'
    Send-IrisKey 37
    Test-IrisRange 'position' 2 $false
    $pause = Get-IrisFocus 'transport' '播放' $true
"""


SHORTCUT_ERRORS = r"""
} catch {
    $failure = $_
    $reason = switch -CaseSensitive ($failure.Exception.Message) {
        'wrong owner' { 'owner' }
        'timed out' { 'timeout' }
        'foreground changed' { 'inactive' }
        'wrong review line' { 'mismatch' }
        'unexpected change' { 'count' }
        'ambiguous node' { 'duplicate' }
        'player exited' { 'exited' }
        'target no longer focused' { 'focus' }
        'retired action accepted' { 'accepted' }
        default { 'failed' }
    }
    $code = $stage + '-' + $reason
    if ($script:phase) { $code = $script:phase + '-' + $code }
    if ($code -cnotmatch '^[a-z][a-z0-9_-]{0,63}$') { $code = 'shortcut-failed' }
    [Console]::Error.WriteLine(('UIA {0} line {1} {2}' -f $code, $failure.InvocationInfo.ScriptLineNumber,
        $failure.Exception.GetBaseException().GetType().Name))
    exit 1
}
"""


def shortcut_helper(*, importing):
    if __package__:
        from . import probe_profile_uia as profile
    else:
        import probe_profile_uia as profile

    def part(source, start=None, end=None):
        for marker in (start, end):
            if marker and source.count(marker) != 1:
                raise RuntimeError("unrecognized shortcut helper")
        return source[source.index(start) if start else 0:source.index(end) if end else None]

    prefix = part(UIA, end="    function Test-IrisStatus(")
    checks = (part(UIA, "    function Test-IrisRange(", "    function Open-IrisDialog(")
              + part(UIA, "    function Get-IrisDialog()", "    function Get-IrisReturn()")
              + part(profile.PROFILE, "    function Get-ProfileDialog(", "    function Test-ProfileSettings("))
    ending = part(UIA, "\n    $stage = 'shutdown'\n", "\n} catch {") + SHORTCUT_ERRORS
    insert = "\n'@\n\n    function Wait-Iris"
    if prefix.count(insert) != 1:
        raise RuntimeError("unrecognized UIA entry")
    if importing:
        if __package__:
            from . import probe_library_uia as library
        else:
            import probe_library_uia as library
        if not callable(getattr(library, "prepare_picker_home", None)):
            raise RuntimeError("shortcut import requires the owner-pinned library picker")
        api = _keymap_api(library.PICKER_API)
        actions = _import_picker(api, library.PICKER) + IMPORT_ACTIONS
    else:
        api, actions = CLICK_API, SHORTCUT_ACTIONS
    code = prefix.replace(insert, api + insert) + checks + SHORTCUT_COMMON + actions + ending
    compact = "\n".join(line.lstrip(" ") for line in code.splitlines() if not line.lstrip().startswith("# "))
    if len(subprocess.list2cmdline(["powershell", "-Command", compact]).encode("utf-16-le")) // 2 > 32000:
        raise RuntimeError("shortcut helper too large for Windows")
    return compact


def shortcut_observations(*, importing):
    """Validate the whole route, including the focus restored by Escape."""
    rows = []

    def button(node, label):
        rows.append(f"{node} ControlType.Button {label} focus=True")

    def dialog(label):
        rows.append(f"dialog ControlType.Window {label} background=hidden")

    search = "palette-search ControlType.Edit 搜索命令和设置 focus=True"
    launch = "open-palette ControlType.Button 命令面板 focus=True"
    row0 = "palette-row-0"
    video = ("video shortcuts", row0, "视频快捷键")
    pause = ("binding-toggle_pause", "播放 / 暂停")
    editor = "视频 · 播放 / 暂停"
    single = "视频 · 单击画面"
    double = "视频 · 双击画面"

    def result(query, node, label):
        rows.extend([search, "text " + query])
        button(node, label)

    def start(category=video):
        rows.append(launch)
        dialog("命令面板")
        result(*category)
        dialog(category[-1])

    def close(node=row0, label=video[-1]):
        dialog("命令面板")
        button(node, label)
        rows.append(launch)

    def back(node, label):
        dialog(video[-1])
        button(node, label)
        close()

    def review(title="预览快捷键更改", *, cancel=None):
        dialog(title)
        rows.append(f"palette-review ControlType.Document {title} focus=True")
        if title != "录制快捷键" and cancel != "escape":
            button("palette-cancel", "取消")
            if not cancel:
                button("palette-apply", "确认应用")

    def stopped():
        button("transport", "暂停")
        button("transport", "播放")

    def position(value):
        rows.append(f"position ControlType.Slider 播放进度 0/{value}/10")

    def advancing():
        rows.append("shortcut advanced")
        stopped()
        position(7)

    stopped()
    position(7)
    if importing:
        start(("audio shortcuts", row0, "音频快捷键"))
        result("导入快捷键", row0, "导入快捷键…")
        rows.append("keymap picked 音频快捷键")
        dialog("音频快捷键")
        button(row0, "导入快捷键…")
        rows.append("wrong category rejected")
        close(row0, "音频快捷键")
        start()
        result("导入快捷键", row0, "导入快捷键…")
        rows.append("keymap picked 视频快捷键")
        review("预览导入")
        dialog(video[-1])
        button(row0, "导入快捷键…")
        close()
        start(("audio shortcuts", row0, "音频快捷键"))
        result("toggle_pause space", *pause)
        close(row0, "音频快捷键")
        position(2)
        button("transport", "播放")
        advancing()
        start()
        result("toggle_pause ←", *pause)
        dialog(editor)
        result("恢复此项默认键位", row0, "恢复此项默认键位")
        review()
        dialog(editor)
        button(row0, "恢复此项默认键位")
        dialog(video[-1])
        result("中键 切换静音", "gesture-middle_click", "视频 · 鼠标中键")
        close()
        position(2)
        button("transport", "播放")
    else:
        start()
        result("toggle_pause space", *pause)
        dialog(editor)
        result("录制主快捷键", row0, "录制主快捷键")
        review("录制快捷键")
        review(cancel="button")
        dialog(editor)
        button(row0, "录制主快捷键")
        rows.append("retired conflict rejected")
        back(*pause)
        position(2)
        start()
        result("单击", "gesture-single_click_pause", single)
        dialog(single)
        result("清除此手势", "gesture-clear", "清除此手势")
        review()
        dialog(single)
        result("播放或暂停", "gesture-assign-toggle_playback", "播放或暂停")
        review()
        dialog(single)
        button("gesture-assign-toggle_playback", "播放或暂停")
        back("gesture-single_click_pause", single)
        start(("appearance", "palette-appearance", "外观"))
        for query in ("主题 石墨模块", "主题 OLED"):
            result(query, "appearance-theme", "主题")
        close("palette-appearance", "外观")
        for cancelled in (True, False):
            start()
            result("双击", "gesture-video_double_click", double)
            dialog(double)
            result("打开命令面板", "gesture-assign-open_palette", "打开命令面板")
            review(cancel="escape" if cancelled else None)
            dialog(double)
            button("gesture-assign-open_palette", "打开命令面板")
            if cancelled:
                rows.append("retired gesture rejected")
            back("gesture-video_double_click", double)
            if cancelled:
                position(2)
                advancing()
        dialog("命令面板")
        rows.append(search)
        button("transport", "播放")
        position(7)
    return rows + ["nodes removed"]


def validate(pid, output, *, m2=False):
    pause = "transport ControlType.Button 暂停 focus=True"
    play = "transport ControlType.Button 播放 focus=True"
    jump = "jump-time ControlType.Button 跳转到指定时间 focus=True"
    dialog = "dialog ControlType.Window 跳转到指定时间 background=hidden"
    edit = "seek-field ControlType.Edit 跳转时间 focus=True"
    expected = [
        pause, play, "volume ControlType.Slider 音量 0/37/100",
        "position ControlType.Slider 播放进度 0/1.5/10",
        jump, dialog, edit, "text 时间", "text 00:08",
        "jump-accept ControlType.Button 跳转 focus=True", jump,
        "position ControlType.Slider 播放进度 0/8/10",
        dialog, edit, "retired cancel rejected", "jump-cancel ControlType.Button 取消 focus=True",
        jump, play, pause, "clock advanced",
    ]
    if m2:
        first = "input-status ControlType.StatusBar 1/2  已选媒体  Iris 红 蓝 #1.y4m observed"
        second = "input-status ControlType.StatusBar 2/2  已选媒体  Iris 章节 #2.mka observed"
        time = "position ControlType.Slider 播放进度 "
        volume = "volume ControlType.Slider 音量 "
        level = volume + "0/42/100"
        opened = "open ControlType.Button 打开文件 focus=True"
        speed = "speed-options ControlType.Button 播放速度设置 focus=True"
        subtitles = "subtitle-settings ControlType.Button 外挂字幕与同步 focus=True"
        output_settings = "audio-output-settings ControlType.Button 音频输出与音效 focus=True"
        audio = "audio-settings ControlType.Button 音轨与音画同步 focus=True"
        panel = "dialog ControlType.Window 音轨与音画同步 background=hidden"
        boost = "audio-option-0 ControlType.Button 开启音量增益（上限 200%） focus=True"
        bound = "audio-option-0 ControlType.Button 关闭音量增益（上限 100%） focus=True"
        mute = "mute ControlType.Button 静音 focus=True"
        unmute = "mute ControlType.Button 取消静音 focus=True"
        next_input = "input-next ControlType.Button 下一项 focus=True"
        previous = "prev-chapter ControlType.Button 上一章节 focus=True"
        mark = "ab-loop-action ControlType.Button 设置 A 点 focus=True"
        clear = "ab-loop ControlType.StatusBar 区间循环，A-B 未设 observed"
        one, two, three = (f"chapter-position ControlType.StatusBar 第 {n} 章，共 3 章 observed"
                           for n in (1, 2, 3))
        expected.extend([
            play, first, time + "0/1.5/10", opened, play, jump, time + "focus=True", mark,
            volume + "focus=True", level, time + "0/1.5/10",
            speed, subtitles, output_settings, audio, panel, boost, bound, audio, volume + "0/42/200", volume + "0/137/200",
            volume + "focus=True", speed, subtitles, output_settings, audio, panel, bound, "retired audio-close rejected", boost, audio, volume + "0/100/100",
            level, volume + "focus=True", speed, subtitles, output_settings, audio, mute, unmute, level, "screen ControlType.Button 全屏 focus=True",
            "input-previous ControlType.Button 上一项 focus=True", next_input,
            "help-feedback ControlType.Button 帮助与反馈 focus=True",
            "new-window ControlType.Button 新建窗口 focus=True",
            "gallery ControlType.Button 图库侧栏 focus=True",
            "open-palette ControlType.Button 命令面板 focus=True", opened, next_input,
            "input-status ControlType.StatusBar 2/2  待选媒体  Iris 章节 #2.mka observed",
            time + "0/1.5/10", "input-play ControlType.Button 播放 focus=True", next_input,
            first, second, pause, play, "retired transport rejected", "retired volume rejected",
            "retired mute rejected", level, unmute, mute, time + "0/1.5/18", one,
            time + "focus=True", previous, "next-chapter ControlType.Button 下一章节 focus=True",
            mark, volume + "focus=True", two, time + "0/6/18", three, time + "0/12/18",
            "next-chapter ControlType.Button 下一章节 disabled=True", previous, mark, two, time + "0/6/18",
            "ab-loop-action ControlType.Button 设置 B 点 focus=True",
            "ab-loop ControlType.StatusBar 区间循环，A 00:06 observed",
            first, pause, play, "retired loop rejected", clear, level,
            second, pause, play, "retired chapter rejected", one, clear,
        ])
    expected.append("nodes removed")
    _compare(pid, output, expected)


def validate_local(pid, output, *, private):
    def focus(name, label, role="Button"):
        return f"{name} ControlType.{role} {label} focus=True"

    def dialog(label):
        return f"dialog ControlType.Window {label} background=hidden"

    play = focus("transport", "播放")
    launcher = focus("open-palette", "命令面板")
    panel = dialog("命令面板")
    search = focus("palette-search", "搜索命令和设置", "Edit")
    account = focus("palette-account", "账号与同步")
    page = dialog("账号与同步")
    open_account = [panel, search, "text guest sync", account, page]
    close_account = [panel, account, launcher]
    expected = [focus("transport", "暂停"), play]
    if private:
        expected += ["launch-mode ControlType.StatusBar 隐私窗口（实验） observed"]
    expected += [launcher, *open_account]
    if private:
        expected += ["local private"]
    else:
        toggle = "palette-local-recording"
        pause = focus(toggle, "暂停本窗口的错误计数")
        resume = focus(toggle, "恢复本窗口的错误计数")
        expected += [
            "local recording", search, "text 本机诊断", pause, resume, page, "local paused",
            *close_account, *open_account, "local paused", search, "text 本机诊断", resume, pause, page,
            "local recording", "retired pause-recording rejected", *close_account, *open_account, "local recording",
        ]
    expected += [
        search, "text 离线反馈", focus("palette-feedback", "离线反馈"), dialog("帮助与离线反馈"),
        focus("feedback-field", "反馈内容", "Edit"), "local empty feedback", launcher,
        "retired account-feedback rejected",
    ]
    expected += [panel] if private else [*open_account, "local recording"]
    expected += [search, "text 插件中心", focus("palette-plugins", "插件中心"), dialog("插件中心")]
    close = focus("plugins-close", "关闭插件中心")
    scope = "plugin-scope ControlType.StatusBar "
    if private:
        expected += [scope + "隐私窗口只使用内置功能，不显示普通资料的插件和授权。", close]
    else:
        expected += [
            scope + "还没有插件。无需安装插件也能打开本地视频、音频和图片。",
            focus("plugins-browse", "选择本地插件目录 JSON 文件"), focus("plugins-examples", "隔离示例"),
        ]
    expected += [focus("plugins-refresh", "刷新插件状态"), close, dialog("插件中心")]
    if private:
        expected += ["local private inventory"]
    else:
        inspect = focus("plugins-bundle-inspect", "核验随附包，查看来源和权限状态，不安装或运行插件")
        denied = "ControlType.Group focus=True approval=missing install=denied grants=none running=no"
        expected += [
            focus("plugins-offline-open", "选择离线插件包，核验独立签名审批后再确认安装或更新"),
            inspect, dialog("随附包核验"),
            f"bundle iris.guides 0.0.7 {denied}", f"bundle iris.webdav 0.0.13 {denied}",
            focus("plugins-refresh", "返回插件列表"), dialog("插件中心"), inspect,
            "retired bundle-list rejected", "local offline inventory",
        ]
    _compare(pid, output, [*expected, launcher, play, "nodes removed"])


def _compare(pid, output, expected):
    rows = output.splitlines()
    if len(rows) != len(expected):
        raise RuntimeError("missing or duplicated Windows UIA observations")
    for index, (actual, wanted) in enumerate(zip(rows, expected, strict=True), 1):
        if actual != f"{pid} {wanted}":
            raise RuntimeError(f"unexpected Windows UIA observation {index}")


def run(binary: Path, *, m2=False, local_accessibility=False, shortcuts=False, shortcut_import=False):
    if sys.platform != "win32":
        raise RuntimeError("Windows UIA requires a visible Windows desktop")
    binary = binary.resolve(strict=True)
    if shortcuts or shortcut_import:
        if m2 or local_accessibility or (shortcuts and shortcut_import):
            raise RuntimeError("run shortcut scenarios separately")
        _window(binary, m2=False, importing=shortcut_import)
        if shortcut_import:
            print("Verified Windows scoped keymap import, audio isolation and local keyboard reset")
        else:
            print("Verified Windows conflict cancellation, theme change and exclusive single and double clicks")
        return
    if local_accessibility:
        if m2:
            raise RuntimeError("run M2 and local accessibility separately")
        if __package__:
            from . import probe_feedback_uia as feedback
        else:
            import probe_feedback_uia as feedback
        for private in (False, True):
            _window(binary, m2=False, private=private)
        feedback.run(binary)
        print("Verified Windows UIA guest diagnostics, feedback return and offline plugin controls")
        return
    _window(binary, m2=m2)
    print("Verified Windows UIA controls, focus, text, playback, retired nodes and cleanup")
    if m2:
        print("Verified M2 Tab order, audio controls, queue shortcuts and chapter navigation")


def _window(binary, *, m2, private=None, importing=None):
    local = private is not None
    shortcut = importing is not None
    if shortcut:
        if local or m2:
            raise RuntimeError("unsafe shortcut probe mode")
        script = shortcut_helper(importing=importing)
    else:
        script = local_helper(private=private) if local else UIA
    with tempfile.TemporaryDirectory(prefix="iris-uia-") as temp:
        root = Path(temp).resolve()
        if importing:
            if __package__:
                from . import probe_library_uia as library
            else:
                import probe_library_uia as library
            if not re.fullmatch(r"[a-zA-Z]:", root.drive) or "%" in str(root):
                raise RuntimeError("a local Windows temporary folder is required")
            library.prepare_picker_home(root)
            (root / "keys").mkdir()
            with (root / "keys/video.json").open("xb") as data:
                data.write(SHORTCUT_FILE.encode("ascii"))
        clip = root / "Iris 红 蓝 #1.y4m"
        write_clip(clip)
        inputs = ["--private-window", clip] if private else [clip]
        if m2:
            chapters = root / "Iris 章节 #2.mka"
            write_chapters(chapters)
            inputs.append(chapters)
        env = environment("windows", root, os.environ)
        shell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        streams = dict(stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        player = subprocess.Popen([binary, *inputs], cwd=root, env=env, **streams)
        try:
            helper_env = dict(env, IRIS_UIA_PID=str(player.pid))
            if m2 or local or shortcut:
                helper_env["IRIS_UIA_M2"] = "1"
            report = subprocess.run(
                [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", script],
                cwd=root, env=helper_env, stdin=subprocess.DEVNULL,
                creationflags=subprocess.CREATE_NO_WINDOW, capture_output=True, timeout=75 if m2 or local or shortcut else 40,
                encoding="utf-8", errors="replace",
            )
            if report.returncode or report.stderr:
                detail = report.stderr.strip()
                if re.fullmatch(r"UIA [a-z-]+ line [0-9]+ [a-zA-Z]+", detail) or (
                    shortcut and re.fullmatch(r"UIA [a-z][a-z0-9_-]{0,63} line [0-9]+ [a-zA-Z]+", detail)
                ):
                    raise RuntimeError(detail)
                raise RuntimeError(f"Windows UIA helper failed (exit {report.returncode})")
            if player.wait(timeout=3):
                raise RuntimeError("Iris failed during Windows UIA probe")
            if shortcut:
                _compare(player.pid, report.stdout, shortcut_observations(importing=importing))
            elif local:
                validate_local(player.pid, report.stdout, private=private)
            else:
                validate(player.pid, report.stdout, m2=m2)
            if any(root.glob("iris-next-dev-*")):
                raise RuntimeError("unreleased temporary profile")
        except subprocess.TimeoutExpired:
            raise RuntimeError("Windows UIA probe timed out") from None
        finally:
            if player.poll() is None:
                player.kill()
                player.wait(timeout=5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True, help="Iris Next executable")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--m2", action="store_true", help="also verify Tab, volume, queue and chapters")
    mode.add_argument("--shortcuts", action="store_true", help="check conflict cancellation, theme and mouse bindings")
    mode.add_argument("--shortcut-import", action="store_true", help="check a temporary video keymap via the owned picker")
    mode.add_argument("--local-accessibility", action="store_true",
                      help="verify guest diagnostics, offline feedback, restart and plugin controls (devtools)")
    args = parser.parse_args()
    try:
        run(args.bin, m2=args.m2, local_accessibility=args.local_accessibility, shortcuts=args.shortcuts,
            shortcut_import=args.shortcut_import)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Windows UIA launch or cleanup failed ({type(error).__name__})")
