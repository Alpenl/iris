"""Exercise Windows UI Automation against an ordinary Iris window on a visible desktop.

Use an idle desktop. The probe stops on foreground loss. Its ten-second red/blue
clip and optional silent chapter track are synthetic. These UIA actions do not
exercise a hardware keyboard, IME, screen reader, or compositor.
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

    function Wait-Iris($step, $read) {
        $script:stage = $step
        $timer = [Diagnostics.Stopwatch]::StartNew()
        do {
            if ($player.HasExited) { throw 'player exited' }
            $result = & $read
            if ($result) { return $result }
            Start-Sleep -Milliseconds 60
        } while ($timer.ElapsedMilliseconds -lt 6000)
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
    rows = output.splitlines()
    if len(rows) != len(expected):
        raise RuntimeError("missing or duplicated Windows UIA observations")
    for index, (actual, wanted) in enumerate(zip(rows, expected, strict=True), 1):
        if actual != f"{pid} {wanted}":
            raise RuntimeError(f"unexpected Windows UIA observation {index}")


def run(binary: Path, *, m2=False):
    if sys.platform != "win32":
        raise RuntimeError("Windows UIA requires a visible Windows desktop")
    binary = binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="iris-uia-") as temp:
        root = Path(temp).resolve()
        clip = root / "Iris 红 蓝 #1.y4m"
        write_clip(clip)
        inputs = [clip]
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
            if m2:
                helper_env["IRIS_UIA_M2"] = "1"
            report = subprocess.run(
                [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", UIA],
                cwd=root, env=helper_env, stdin=subprocess.DEVNULL,
                creationflags=subprocess.CREATE_NO_WINDOW, capture_output=True, timeout=75 if m2 else 40,
                encoding="utf-8", errors="replace",
            )
            if report.returncode or report.stderr:
                detail = report.stderr.strip()
                if re.fullmatch(r"UIA [a-z-]+ line [0-9]+ [a-zA-Z]+", detail):
                    raise RuntimeError(detail)
                raise RuntimeError(f"Windows UIA helper failed (exit {report.returncode})")
            if player.wait(timeout=3):
                raise RuntimeError("Iris failed during Windows UIA probe")
            validate(player.pid, report.stdout, m2=m2)
            if any(root.glob("iris-next-dev-*")):
                raise RuntimeError("unreleased temporary profile")
        except subprocess.TimeoutExpired:
            raise RuntimeError("Windows UIA probe timed out") from None
        finally:
            if player.poll() is None:
                player.kill()
                player.wait(timeout=5)
    print("Verified Windows UIA controls, focus, text, playback, retired nodes and cleanup")
    if m2:
        print("Verified M2 Tab order, audio controls, queue shortcuts and chapter navigation")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True, help="Iris Next executable")
    parser.add_argument("--m2", action="store_true", help="also verify Tab, volume, queue and chapters")
    args = parser.parse_args()
    try:
        run(args.bin, m2=args.m2)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Windows UIA launch or cleanup failed ({type(error).__name__})")
