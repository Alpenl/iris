"""Check the ordinary sample feed on an idle, visible Windows desktop.

Use the existing process-scoped UIA driver with a silent synthetic clip and a
temporary profile. Read native rectangles, selection and draft values only.
"""
import argparse
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
try:
    import probe_gallery_uia as gallery
    import probe_profile_uia as profile
finally:
    del sys.path[0]


FEED = r"""
    if ($player.SessionId -eq 0) { throw 'interactive desktop required' }
    $privateMode = $false
    $choice = [System.Windows.Automation.SelectionItemPattern]::Pattern
    $valuePattern = [System.Windows.Automation.ValuePattern]::Pattern
    $items = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::ListItem)

    function Invoke-Feed($name) {
        $id = 'feed-' + $name
        $button = Wait-Iris $id { Find-IrisNode $id }
        $script:lastFeed = $name
        Invoke-IrisButton $button
    }

    # An aria-expanded button exposes ExpandCollapse on Windows. Check the
    # required direction before acting, never toggle or retry a request.
    function Set-FeedExpanded([bool]$open) {
        $step = if ($open) { 'feed-expand' } else { 'feed-collapse' }
        $button = Wait-Iris $step { Find-IrisNode 'feed-expand' }
        Assert-IrisOwner $button
        $label = if ($open) { '展开' } else { '收起' }
        $state = if ($open) { 'Collapsed' } else { 'Expanded' }
        if ($button.Current.ControlType -ne $types::Button -or !$button.Current.IsEnabled -or
            $button.Current.Name -cne $label) { throw 'wrong disclosure button' }
        $script:stage = $step + '-pattern'
        $pattern = $button.GetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern)
        if ($pattern.Current.ExpandCollapseState.ToString() -cne $state) { throw 'wrong disclosure state' }
        $script:lastFeed = 'expand'
        $script:stage = $step + '-action'
        Assert-IrisOwner $button
        if ($open) { $pattern.Expand() } else { $pattern.Collapse() }
    }

    function Read-Row($lane, $n, $draft = $false) {
        $listId = "feed-view-$lane"
        $id = "feed-$lane-row-$n"
        $row = Wait-Iris $id {
            try {
                $list = Find-IrisNode $listId
                if (!$list -or $list.Current.ControlType -ne $types::List) { return }
                $item = Find-IrisNode $id $list
                if (!$item -or $item.Current.ControlType -ne $types::ListItem -or
                    !$item.Current.Name.StartsWith("#$n · ") -or
                    !$item.Current.Name.Contains('选中 附件 A') -or
                    $item.Current.Name.Contains('有草稿') -ne $draft -or
                    !$item.GetCurrentPattern($choice).Current.IsSelected) { return }
                if ($item.Current.HasKeyboardFocus) { $script:focused = $item }
                elseif ($list.Current.HasKeyboardFocus) { $script:focused = $list }
                else {
                    # Only report fixture IDs and counts, never window or draft text.
                    $count = $list.FindAll($scope, $items).Count
                    $focus = 'other'
                    if ($script:lastFeed) {
                        $last = Find-IrisNode ('feed-' + $script:lastFeed)
                        if ($last -and $last.Current.HasKeyboardFocus) { $focus = 'button' }
                    }
                    $script:stage = "feed-$script:lastFeed-row-$lane-$n-count-$count-focus-$focus"
                    return
                }
                if ($list.FindAll($scope, $items).Count -gt 32) { throw 'unbounded projection' }
                $item
            } catch [System.Windows.Automation.ElementNotAvailableException] {}
        }
        Assert-IrisOwner $row
        Assert-IrisOwner $script:focused
        if (!$script:focused.Current.HasKeyboardFocus) { throw 'lost row focus' }
        if ($n -eq 8 -and !$row.Current.Name.StartsWith('#8 · 1 · ')) { throw 'not the repost' }
        [Console]::WriteLine(('{0} row {1} {2} {3}' -f $player.Id, $lane, $n, $draft))
    }

    function Move-Row($key, $n, $draft = $false) {
        $script:stage = "feed-key-$key-to-$n"
        Assert-IrisOwner $script:focused
        if ($key -notin @(35,36,40)) { throw 'unexpected key' }
        if (!$script:focused.Current.HasKeyboardFocus) {
            $script:stage = "feed-key-$key-to-$n-focus"
            throw 'lost focus'
        }
        if (![IrisProbe.Window]::ListKey($handle, $player.Id, $key)) {
            $script:stage = "feed-key-$key-to-$n-dispatch"
            throw 'key rejected'
        }
        Read-Row 0 $n $draft
    }

    function Read-Order($first, $next) {
        # A sort preserves the selection. Wait for the new physical order,
        # not just the same accessible name from the previous frame.
        $null = Wait-Iris "feed-order-$first-$next" {
            $list = Find-IrisNode 'feed-view-0'
            if (!$list -or $list.Current.ControlType -ne $types::List) { return }
            $item = Find-IrisNode "feed-0-row-$first" $list
            $neighbor = Find-IrisNode "feed-0-row-$next" $list
            if (!$item -or !$neighbor -or $neighbor.Current.ControlType -ne $types::ListItem) { return }
            $bounds = $list.Current.BoundingRectangle
            $a = $item.Current.BoundingRectangle
            $b = $neighbor.Current.BoundingRectangle
            $a.Width -gt 0 -and $a.Height -gt 0 -and $b.Height -gt 0 -and
                $a.Top -ge ($bounds.Top - 2) -and $a.Bottom -le ($bounds.Bottom + 2) -and
                [Math]::Abs($a.Bottom - $b.Top) -le 2 -and
                !$neighbor.GetCurrentPattern($choice).Current.IsSelected
        }
        [Console]::WriteLine(('{0} visible order {1} {2}' -f $player.Id, $first, $next))
        Read-Row 0 $first
    }

    function Edit-Row($n, $expected, $replacement) {
        Invoke-Feed 'draft'
        $field = Wait-Iris 'draft-field' {
            $node = Find-IrisNode 'feed-draft-field'
            if ($node -and $node.Current.HasKeyboardFocus) { $node }
        }
        $dialog = Find-IrisNode 'feed-draft-dialog'
        if (!$dialog -or $dialog.Current.ControlType -ne $types::Window -or
            $dialog.Current.Name -cne "第 $n 条的临时草稿" -or (Find-IrisNode 'feed-panel') -or
            $field.Current.ControlType -ne $types::Edit -or
            $field.GetCurrentPattern($valuePattern).Current.Value -cne $expected) { throw 'wrong draft' }
        if ($script:lastKeep) { Test-IrisRetired 'draft' { $script:lastKeep.Invoke() } }
        $script:lastKeep = (Find-IrisNode 'feed-draft-keep').GetCurrentPattern($invoke)
        if ($replacement) { Test-IrisText $field $replacement }
        $script:focused = $field
        Send-IrisKey 13
        # Observe the incoming panel first. The outgoing editor can disappear
        # between FindAll and Current.ProcessId. Never use it for the next key.
        $script:focused = $null
        $panel = Wait-Iris 'draft-return' { Find-IrisNode 'feed-panel' }
        $script:stage = 'draft-return-panel'
        Assert-IrisOwner $panel
        if ($panel.Current.ControlType -ne $types::Window -or $panel.Current.Name -cne '原生合成信息流' -or
            (Find-IrisNode 'feed-draft-field') -or (Find-IrisNode 'feed-draft-dialog')) {
            throw 'wrong draft return'
        }
        $script:stage = 'draft-return-retired'
        try {
            $null = $field.GetCurrentPropertyValue($element::NameProperty)
            throw 'draft field still available'
        } catch [System.Windows.Automation.ElementNotAvailableException] {}
        Assert-IrisOwner $panel
        [Console]::WriteLine(('{0} draft {1} [{2}]' -f $player.Id, $n, $expected))
    }

    function Read-Geometry($phase) {
        $imageY = 0
        $imageHeight = 0
        if ($phase -cne 'before') {
            $image = Wait-Iris 'waveform' { Find-IrisNode 'feed-0-wave-1' }
            if ($image.Current.ControlType -ne $types::Image -or
                !$image.Current.Name.StartsWith('附件 A 波形')) { throw 'wrong waveform' }
            $rect = $image.Current.BoundingRectangle
            $imageY = $rect.Top
            $imageHeight = $rect.Height
        } elseif (Find-IrisNode 'feed-0-wave-1') { throw 'unexpected waveform' }
        $selected = Find-IrisNode 'feed-0-row-1'
        $neighbor = Find-IrisNode 'feed-0-row-2'
        if (!$selected -or !$neighbor -or !$selected.GetCurrentPattern($choice).Current.IsSelected -or
            $neighbor.GetCurrentPattern($choice).Current.IsSelected) { throw 'missing adjacent rows' }
        $a = $selected.Current.BoundingRectangle
        $b = $neighbor.Current.BoundingRectangle
        [Console]::WriteLine(([string]::Format([cultureinfo]::InvariantCulture,
            '{0} geometry {1} {2:F2} {3:F2} {4:F2} {5:F2} {6:F2} {7:F2}',
            $player.Id, $phase, $a.Top, $a.Height, $b.Top, $b.Height, $imageY, $imageHeight)))
    }

    $playing = Get-IrisFocus 'transport' '暂停' $true
    Invoke-IrisButton $playing
    $pause = Get-IrisFocus 'transport' '播放' $false
    $start = Get-IrisFocus 'open-palette' '命令面板' $true
    Invoke-IrisButton $start
    $commands = Get-ProfileDialog '命令面板'
    $open = Get-ProfileResult $commands '合成信息流' 'palette-feed' '浏览合成信息流'
    Invoke-IrisButton $open
    $null = Get-ProfileDialog '原生合成信息流'
    Read-Row 0 1
    Invoke-Feed 'more'
    Test-IrisStatus 'feed-status' '已加载更多条目'
    # List mutations may replace the active UIA descendant. Demand the
    # same selected item and actual native focus before posting any key.
    Read-Row 0 1
    Move-Row 35 64
    Invoke-Feed 'sort'
    Read-Order 64 63
    Move-Row 40 63
    Invoke-Feed 'sort'
    Read-Order 63 64
    Move-Row 40 64
    Move-Row 36 1
    Edit-Row 1 '' '首帖'
    Read-Row 0 1 $true
    Read-Geometry 'before'
    Set-FeedExpanded $true
    Read-Geometry 'expanded'
    Invoke-Feed 'insert'
    Test-IrisStatus 'feed-status' '顶部已新增一条，原阅读位置已保留'
    Read-Geometry 'inserted'
    Read-Row 0 1 $true
    Set-FeedExpanded $false
    # Wait for the persistent button to report the new state before checking
    # the old waveform. An outgoing image can go stale during FindAll.
    $null = Wait-Iris 'collapsed' {
        $button = Find-IrisNode 'feed-expand'
        if (!$button -or $button.Current.Name -cne '展开') { return }
        if ($button.Current.ControlType -ne $types::Button -or !$button.Current.IsEnabled) {
            throw 'wrong collapsed button'
        }
        $pattern = $button.GetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern)
        $pattern.Current.ExpandCollapseState.ToString() -ceq 'Collapsed'
    }
    $script:stage = 'collapsed-image'
    if (Find-IrisNode 'feed-0-wave-1') { throw 'waveform still visible' }
    Read-Row 0 1 $true
    Send-IrisKey 34
    Read-Row 0 6
    Move-Row 40 7
    Move-Row 40 8
    Edit-Row 8 '' '转帖'
    Read-Row 0 8 $true
    Invoke-Feed 'save'
    Test-IrisStatus 'feed-status' '已记住此视图的条目和附件'
    Invoke-Feed 'split'
    Read-Row 1 1
    Edit-Row 1 '' '右侧'
    Read-Row 1 1 $true
    Invoke-Feed 'split'
    Read-Row 0 8 $true
    Edit-Row 8 '转帖' ''
    Read-Row 0 8 $true
    Invoke-Feed 'remove'
    Read-Row 0 9
    Test-IrisStatus 'feed-status' '原条目已移除，已定位邻近条目，保存的位置未更改'
    Invoke-Feed 'restore'
    Test-IrisStatus 'feed-status' '定位不存在或原条目已移除，请重新选择'
    Read-Row 0 9
    Move-Row 36 65
    Move-Row 40 1 $true
    Edit-Row 1 '首帖' ''
    Read-Row 0 1 $true
    Send-IrisKey 27
    $null = Get-ProfileReturn
    $pause = Find-IrisNode 'transport'
    if (!$pause -or $pause.Current.Name -cne '播放') { throw 'browsing changed playback' }
    Write-IrisNode $pause 'unchanged'
"""


def helper():
    source = profile.helper()
    marker = "\n'@\n\n    function Wait-Iris"
    start, end = "    function Get-ProfileDialog", "    function Test-ProfileSettings"
    if (source.count(marker) != 1 or source.count(profile.PROFILE) != 1
            or profile.PROFILE.count(start) != 1 or profile.PROFILE.count(end) != 1):
        raise RuntimeError("unexpected Windows UIA driver")
    dialogs = start + profile.PROFILE.partition(start)[2].partition(end)[0]
    return source.replace(marker, gallery.LIST_KEYS + marker).replace(profile.PROFILE, dialogs + FEED)


EXPECTED = """\
transport ControlType.Button 暂停 focus=True
transport ControlType.Button 播放 focus=True
open-palette ControlType.Button 命令面板 focus=True
dialog ControlType.Window 命令面板 background=hidden
palette-search ControlType.Edit 搜索命令和设置 focus=True
text 合成信息流
palette-feed ControlType.Button 浏览合成信息流 focus=True
dialog ControlType.Window 原生合成信息流 background=hidden
row 0 1 False
feed-status ControlType.StatusBar 已加载更多条目 observed
row 0 1 False
row 0 64 False
visible order 64 63
row 0 64 False
row 0 63 False
visible order 63 64
row 0 63 False
row 0 64 False
row 0 1 False
text 首帖
draft 1 []
row 0 1 True
geometry before
geometry expanded
feed-status ControlType.StatusBar 顶部已新增一条，原阅读位置已保留 observed
geometry inserted
row 0 1 True
row 0 1 True
row 0 6 False
row 0 7 False
row 0 8 False
retired draft rejected
text 转帖
draft 8 []
row 0 8 True
feed-status ControlType.StatusBar 已记住此视图的条目和附件 observed
row 1 1 False
retired draft rejected
text 右侧
draft 1 []
row 1 1 True
row 0 8 True
retired draft rejected
draft 8 [转帖]
row 0 8 True
row 0 9 False
feed-status ControlType.StatusBar 原条目已移除，已定位邻近条目，保存的位置未更改 observed
feed-status ControlType.StatusBar 定位不存在或原条目已移除，请重新选择 observed
row 0 9 False
row 0 65 False
row 0 1 True
retired draft rejected
draft 1 [首帖]
row 0 1 True
open-palette ControlType.Button 命令面板 focus=True
transport ControlType.Button 播放 unchanged
nodes removed
""".splitlines()


def validate(pid, output):
    """Fail on missing or reordered steps, foreign nodes, drift and overlap."""
    rows = output.splitlines()
    if type(pid) is not int or pid <= 0 or len(rows) != len(EXPECTED):
        raise RuntimeError("incomplete feed trace")
    geometry = []
    for row, expected in zip(rows, EXPECTED):
        prefix = f"{pid} {expected}"
        if not expected.startswith("geometry "):
            if row != prefix:
                raise RuntimeError("unexpected feed action or owner")
            continue
        match = re.fullmatch(re.escape(prefix) + r"( -?[0-9]{1,7}\.[0-9]{2}){6}", row)
        if not match:
            raise RuntimeError("missing native row bounds")
        rect = list(map(float, row.split()[-6:]))
        top, height, neighbor, second, wave, size = rect
        if height <= 0 or second <= 0 or not math.isclose(top + height, neighbor, abs_tol=2):
            raise RuntimeError("adjacent rows overlap or have a gap")
        if not geometry:
            if (wave, size) != (0, 0):
                raise RuntimeError("unexpected initial preview")
        elif (size <= 0 or wave < top - 2 or wave + size > neighbor + 2
              or height < geometry[0][1] + size - 2 or abs(top - geometry[0][0]) > 2):
            raise RuntimeError("the image did not grow its own anchored row")
        geometry.append(rect)
    if any(abs(a - b) > 2 for a, b in zip(geometry[1], geometry[2])):
        raise RuntimeError("top insertion moved or replaced a visible row")
    return geometry


def run(binary):
    if sys.platform != "win32":
        raise RuntimeError("feed UIA requires an idle visible Windows desktop")
    binary = binary.resolve(strict=True)
    source = helper()
    with tempfile.TemporaryDirectory(prefix="iris-feed-uia-") as directory:
        root = Path(directory).resolve()
        env = profile.base.environment("windows", root, os.environ)
        shell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        profile._write_media(root)
        clip = root / "media" / "clip.y4m"
        before = profile._snapshot(clip.parent)
        player = subprocess.Popen([binary, "--", clip], cwd=root, env=env, stdin=subprocess.DEVNULL,
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            output = profile._command(
                [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", source],
                root, dict(env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_M2="1"), 75,
            )
            if player.wait(timeout=3) or any(root.glob("iris-next-dev-*")):
                raise RuntimeError("feed player or temporary profile did not close")
            geometry = validate(player.pid, output)
            if profile._snapshot(clip.parent) != before:
                raise RuntimeError("the silent clip changed")
        finally:
            if player.poll() is None:
                player.kill()
                player.wait(timeout=5)
    print("Verified feed selection, draft separation and paused playback. UIA row bounds", geometry)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True, help="Iris Next executable")
    try:
        run(parser.parse_args().bin)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Feed UIA launch or cleanup failed ({type(error).__name__})")
