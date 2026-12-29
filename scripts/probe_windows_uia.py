"""Exercise Windows UI Automation against an ordinary Iris window on a visible desktop.

The only input is the synthetic ten-second red/blue clip. UIA actions and text
readback do not exercise an IME, a screen reader, or the compositor.
"""
import argparse
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

if __package__:
    from .probe_native_window import environment, write_clip
else:
    from probe_native_window import environment, write_clip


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
    $window = $element::FromHandle($handle)

    function Assert-IrisOwner($node) {
        $player.Refresh()
        if ($player.HasExited -or $player.MainWindowHandle -ne $handle -or
            $window.Current.ProcessId -ne $player.Id -or $node.Current.ProcessId -ne $player.Id) {
            throw 'wrong owner'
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

    function Write-IrisNode($node, $state) {
        Assert-IrisOwner $node
        $info = $node.Current
        if (!$info.IsEnabled) { throw 'disabled' }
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
        $role = if ($id -eq 'seek-field') { $types::Edit } else { $types::Button }
        if ($node.Current.ControlType -ne $role -or !$node.Current.IsKeyboardFocusable) {
            throw 'wrong control'
        }
        if ($move) { $node.SetFocus() }
        $null = Wait-Iris ($id + '-focus') { $node.Current.HasKeyboardFocus }
        Write-IrisNode $node ('focus=' + $node.Current.HasKeyboardFocus)
        return $node
    }

    function Test-IrisRange($id, $expected, $write) {
        $script:stage = $id
        $node = Find-IrisNode $id
        if ($node.Current.ControlType -ne $types::Slider) { throw 'wrong slider' }
        $slider = $node.GetCurrentPattern($range)
        if ($slider.Current.IsReadOnly) { throw 'read-only slider' }
        if ($write) { $slider.SetValue($expected) }
        $null = Wait-Iris $id { [Math]::Abs($slider.Current.Value - $expected) -lt 0.05 }
        $v = $slider.Current
        Write-IrisNode $node ([string]::Format([cultureinfo]::InvariantCulture,
            '{0}/{1}/{2}', $v.Minimum, [Math]::Round($v.Value, 1), $v.Maximum))
    }

    function Open-IrisDialog($button) {
        Assert-IrisOwner $button
        $button.GetCurrentPattern($invoke).Invoke()
        $condition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::Window)
        $dialog = Wait-Iris 'dialog' {
            $nodes = $window.FindAll($scope, $condition)
            if ($nodes.Count -eq 1) { $nodes[0] }
        }
        foreach ($id in 'transport', 'position', 'volume', 'jump-time', 'open', 'screen') {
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
    $pause.GetCurrentPattern($invoke).Invoke()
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
    $accept.GetCurrentPattern($invoke).Invoke()
    $jump = Get-IrisReturn
    Test-IrisRange 'position' 8 $false

    $dialog = Open-IrisDialog $jump
    $editor = Get-IrisFocus 'seek-field' '跳转时间' $false $dialog
    $stage = 'retired-cancel'
    try {
        $oldCancel.Invoke()
        throw 'retired cancel accepted'
    } catch [System.Windows.Automation.ElementNotAvailableException] {
        [Console]::WriteLine(('{0} retired cancel rejected' -f $player.Id))
    }
    $cancel = Get-IrisFocus 'jump-cancel' '取消' $true $dialog
    $cancel.GetCurrentPattern($invoke).Invoke()
    $null = Get-IrisReturn

    $play = Get-IrisFocus 'transport' '播放' $true
    $play.GetCurrentPattern($invoke).Invoke()
    $pause = Get-IrisFocus 'transport' '暂停' $false
    $clock = (Find-IrisNode 'position').GetCurrentPattern($range)
    $null = Wait-Iris 'resume' { $clock.Current.Value -gt 8.2 -and $pause.Current.Name -ceq '暂停' }
    [Console]::WriteLine(('{0} clock advanced' -f $player.Id))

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


def validate(pid, output):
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
        jump, play, pause, "clock advanced", "nodes removed",
    ]
    rows = output.splitlines()
    if len(rows) != len(expected):
        raise RuntimeError("missing or duplicated Windows UIA observations")
    for index, (actual, wanted) in enumerate(zip(rows, expected, strict=True), 1):
        if actual != f"{pid} {wanted}":
            raise RuntimeError(f"unexpected Windows UIA observation {index}")


def run(binary: Path):
    if sys.platform != "win32":
        raise RuntimeError("Windows UIA requires a visible Windows desktop")
    binary = binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="iris-uia-") as temp:
        root = Path(temp).resolve()
        clip = root / "Iris 红 蓝 #1.y4m"
        write_clip(clip)
        env = environment("windows", root, os.environ)
        shell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        streams = dict(stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        player = subprocess.Popen([binary, clip], cwd=root, env=env, **streams)
        try:
            report = subprocess.run(
                [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", UIA],
                cwd=root, env=dict(env, IRIS_UIA_PID=str(player.pid)), stdin=subprocess.DEVNULL,
                creationflags=subprocess.CREATE_NO_WINDOW, capture_output=True, timeout=40,
                encoding="utf-8", errors="replace",
            )
            if report.returncode or report.stderr:
                detail = report.stderr.strip()
                if re.fullmatch(r"UIA [a-z-]+ line [0-9]+ [a-zA-Z]+", detail):
                    raise RuntimeError(detail)
                raise RuntimeError(f"Windows UIA helper failed (exit {report.returncode})")
            if player.wait(timeout=3):
                raise RuntimeError("Iris failed during Windows UIA probe")
            validate(player.pid, report.stdout)
            if any(root.glob("iris-next-dev-*")):
                raise RuntimeError("unreleased temporary profile")
        except subprocess.TimeoutExpired:
            raise RuntimeError("Windows UIA probe timed out") from None
        finally:
            if player.poll() is None:
                player.kill()
                player.wait(timeout=5)
    print("Verified Windows UIA controls, focus, text, playback, retired nodes and cleanup")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True, help="Iris Next executable")
    try:
        run(parser.parse_args().bin)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Windows UIA launch or cleanup failed ({type(error).__name__})")
