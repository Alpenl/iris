"""Run the Windows gallery and filmstrip on 398 explicit, synthetic inputs.

Use an idle visible desktop. The probe limits UIA and directed keys to its
own foreground Iris window. It temporarily renames two generated PNGs inside
the isolated album. It never opens a folder picker or modifies user media.
"""
import argparse
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import zlib

if __package__:
    from . import probe_photo_window as photo
    from . import probe_profile_uia as profile
else:
    import probe_photo_window as photo
    import probe_profile_uia as profile


def make_album(root):
    album = root / "album"
    album.mkdir()
    profile.base.write_clip(album / "clip.y4m")
    photo.make_strip(album / "a.png", False)
    photo.make_strip(album / "b.png", True)
    # Pass each occurrence explicitly. This exercises the virtual list
    # without changing the application's budget for folder enumeration.
    paths = [Path("album") / name for name in ("clip.y4m", "a.png", "b.png", "a.png")]
    header = photo._chunk(b"IHDR", struct.pack(">2I5B", 32, 24, 8, 2, 0, 0, 0))
    for i in range(5, 399):
        color = bytes((i & 255, i >> 8, (17 * i) & 255))
        image = zlib.compress((b"\0" + color * 32) * 24)
        path = album / f"p{i:03d}.png"
        with path.open("xb") as stream:
            stream.write(b"\x89PNG\r\n\x1a\n" + header + photo._chunk(b"IDAT", image) + photo._chunk(b"IEND", b""))
        paths.append(path.relative_to(root))
    return paths


# Additional directed keys for lists only. Keep the standard probe's
# dispatch rules and its immediate owner/foreground check on each message.
LIST_KEYS = r"""
public static bool ListKey(IntPtr hwnd, int pid, int key) {
    // End, Home, Up, Down, retry thumbnail, F6.
    if (key != 35 && key != 36 && key != 38 && key != 40 && key != 82 && key != 117)
        return false;
    int scan = (int)MapVirtualKeyW((uint)key, 0);
    int down = 1 | (scan << 16) | (key < 41 ? 1 << 24 : 0);
    int up = down | unchecked((int)0xc0000000);
    return scan != 0 && Active(hwnd, pid) && PostMessageW(hwnd, 0x100, (IntPtr)key, (IntPtr)down)
        && Active(hwnd, pid) && PostMessageW(hwnd, 0x101, (IntPtr)key, (IntPtr)up);
}
"""


GALLERY = r"""
    $choice = [System.Windows.Automation.SelectionItemPattern]::Pattern
    $selection = [System.Windows.Automation.SelectionPattern]::Pattern
    $toggle = [System.Windows.Automation.TogglePattern]::Pattern
    $expand = [System.Windows.Automation.ExpandCollapsePattern]::Pattern
    $itemCondition = [System.Windows.Automation.PropertyCondition]::new($element::ControlTypeProperty, $types::ListItem)
    $first = '1/398  已选媒体  clip.y4m'
    $listing = 'gallery-list'

    function Move-GalleryFixture($slot, $restore) {
        Assert-IrisOwner $window
        if ($slot -notin 397, 398 -or [Environment]::CurrentDirectory -ine $env:TEMP -or
            $env:TEMP -ine $env:USERPROFILE -or
            [IO.Path]::GetFileName($env:TEMP) -cnotmatch '^iris-gallery-uia-[a-z0-9_]+$') {
            throw 'not a probe directory'
        }
        $dir = [IO.Path]::Combine($env:TEMP, 'album')
        $file = [IO.Path]::Combine($dir, ('p{0}.png' -f $slot))
        $from = if ($restore) { $file + '.held' } else { $file }
        $to = if ($restore) { $file } else { $file + '.held' }
        foreach ($part in $env:TEMP, $dir, $from) {
            if ([IO.File]::GetAttributes($part) -band [IO.FileAttributes]::ReparsePoint) { throw 'unexpected link' }
        }
        [IO.File]::Move($from, $to)
    }

    function Send-ListKey($key) {
        Assert-IrisOwner $script:focused
        $info = $script:focused.Current
        if (!$info.HasKeyboardFocus -or
            ($info.ControlType -ne $types::ListItem -and !($key -eq 117 -and $info.AutomationId -ceq 'tools')) -or
            ![IrisProbe.Window]::ListKey($handle, $player.Id, $key)) { throw 'list lost focus' }
    }

    function Get-GalleryItem($index, $label, $move = $false) {
        $strip = $listing -ceq 'photo-filmstrip'
        $title = if ($strip) { '胶片条' } else { '图库项目' }
        $axis = if ($strip) { 'Horizontal' } else { 'Vertical' }
        $list = Wait-Iris $listing { Find-IrisNode $listing }
        if ($list.Current.ControlType -ne $types::List -or !$list.Current.IsKeyboardFocusable -or
            $list.Current.Name -cne $title -or $list.Current.Orientation.ToString() -cne $axis) {
            throw 'wrong list'
        }
        if ($move) {
            Assert-IrisOwner $list
            $list.SetFocus()
        }
        $id = 'gallery-option-' + $index
        $row = Wait-Iris $id {
            try {
                $item = Find-IrisNode $id $list
                if ($item -and $item.Current.Name -ceq $label -and $item.Current.HasKeyboardFocus -and
                    $item.GetCurrentPattern($choice).Current.IsSelected) { $item }
            } catch [System.Windows.Automation.ElementNotAvailableException] {}
        }
        $selected = @($list.GetCurrentPattern($selection).Current.GetSelection())
        $container = $row.GetCurrentPattern($choice).Current.SelectionContainer
        if ($selected.Count -ne 1) { throw 'ambiguous selection' }
        Assert-IrisOwner $selected[0]
        Assert-IrisOwner $container
        if (![System.Windows.Automation.Automation]::Compare($selected[0], $row) -or
            ![System.Windows.Automation.Automation]::Compare($container, $list)) { throw 'selection mismatch' }
        $visible = $list.FindAll($scope, $itemCondition).Count
        if ($row.Current.ControlType -ne $types::ListItem -or !$visible -or $visible -gt 64 -or
            ($strip -and $visible -gt 11)) { throw 'unexpected list projection' }
        $script:focused = $row
        Write-IrisNode $row ($listing + ' selected=True focus=True')
        return $row
    }

    function Test-GalleryPage() {
        $list = Find-IrisNode 'gallery-list'
        # Page Down leaves one full row of overlap. The last row may be partial.
        $page = $list.FindAll($scope, $itemCondition).Count
        if ($page -lt 4) { throw 'gallery viewport too small' }
        Send-IrisKey 34
        $script:focused = Wait-Iris 'gallery-page' {
            # Scrolling recycles the previous virtual rows mid-read.
            try {
                Assert-IrisOwner $list
                foreach ($option in $list.FindAll($scope, $itemCondition)) {
                    Assert-IrisOwner $option
                    if ($option.Current.HasKeyboardFocus -and
                        $option.Current.AutomationId -cmatch '^gallery-option-([0-9]+)$' -and
                        [int]$Matches[1] -ge ($page - 1) -and [int]$Matches[1] -le $page -and
                        $option.GetCurrentPattern($choice).Current.IsSelected) { return $option }
                }
            } catch [System.Windows.Automation.ElementNotAvailableException] {}
        }
        Test-IrisStatus 'input-status' $first
        Send-IrisKey 33
    }

    function Test-GalleryToggle($id, $label, $state, $change = $false) {
        if ($id -cnotin 'photo-actual', 'photo-fit', 'photo-width',
            'photo-keep') { throw 'unexpected toggle' }
        $node = Find-IrisNode $id
        if ($node.Current.Name -cne $label -or $node.Current.ControlType -ne $types::Button) {
            throw 'wrong toggle'
        }
        $pattern = $node.GetCurrentPattern($toggle)
        if ($change) {
            Assert-IrisOwner $node
            if ($pattern.Current.ToggleState.ToString() -ceq $state) { throw 'no toggle transition' }
            $pattern.Toggle()
        }
        $null = Wait-Iris $id { $pattern.Current.ToggleState.ToString() -ceq $state }
        Write-IrisNode $node ('toggle=' + $pattern.Current.ToggleState)
    }

    # Every sidebar setting lives in one menu. It closes on a choice, so read
    # the new state back from a fresh menu.
    function Open-GalleryMenu() {
        $button = Get-IrisFocus 'gallery-more' '列表选项' $true
        Invoke-IrisButton $button
        $null = Get-IrisDialog
    }

    function Set-GalleryChoice($id, $label) {
        Open-GalleryMenu
        $node = Get-IrisFocus $id $label $true
        if ($node.GetCurrentPattern($toggle).Current.ToggleState.ToString() -cne 'Off') { throw 'no transition' }
        Invoke-IrisButton $node
        $null = Wait-Iris 'menu-closed' { !(Find-IrisNode $id) }
    }

    function Test-GalleryChoices($on) {
        Open-GalleryMenu
        foreach ($id in 'gallery-all', 'gallery-photos', 'gallery-media', 'gallery-rows', 'gallery-covers') {
            $state = (Find-IrisNode $id).GetCurrentPattern($toggle).Current.ToggleState.ToString()
            if ($state -cne $(if ($id -cin $on) { 'On' } else { 'Off' })) { throw 'wrong sidebar choice' }
        }
        Send-IrisKey 27
        $null = Get-IrisFocus 'gallery-more' '列表选项' $false
        [Console]::WriteLine(('{0} choices {1}' -f $player.Id, ($on -join ' ')))
    }

    function Test-GalleryWidth($width, $set = $false) {
        $grip = Find-IrisNode 'tools-width'
        if ($grip.Current.Name -cne '内容栏宽度' -or $grip.Current.ControlType -ne $types::Slider -or
            !$grip.Current.IsKeyboardFocusable) { throw 'missing splitter' }
        $slider = $grip.GetCurrentPattern($range)
        if ($slider.Current.IsReadOnly -or $slider.Current.Minimum -ne 320 -or
            $slider.Current.Maximum -lt 352) { throw 'unexpected splitter bounds' }
        if ($set) {
            Assert-IrisOwner $grip
            $grip.SetFocus()
            $null = Wait-Iris 'width-focus' { $grip.Current.HasKeyboardFocus }
            $script:focused = $grip
            Assert-IrisOwner $grip
            $slider.SetValue($width)
        }
        $null = Wait-Iris 'tools-width' { $slider.Current.Value -eq $width }
        Write-IrisNode $grip ('width=' + $slider.Current.Value)
    }

    function Test-GalleryPhoto($status, $title) {
        Test-IrisStatus 'input-status' $status
        $image = Wait-Iris 'photo-image' {
            $item = Find-IrisNode 'photo-image'
            if ($item -and $item.Current.Name -ceq $title) { $item }
        }
        if ($image.Current.ControlType -ne $types::Image -or (Find-IrisNode 'transport') -or
            (Find-IrisNode 'input-play')) { throw 'unexpected photo controls' }
        Write-IrisNode $image 'loaded'
    }

    $pause = Pause-IrisTrack
    Test-IrisStatus 'input-status' $first
    # The rows have already been accepted. Move only our own generated
    # sources aside before thumbnails can be requested by the first reveal.
    Move-GalleryFixture 398 $false
    Move-GalleryFixture 397 $false
    $trigger = Get-IrisFocus 'tools' '展开右栏' $true
    $disclosure = $trigger.GetCurrentPattern($expand)
    if ($disclosure.Current.ExpandCollapseState.ToString() -cne 'Collapsed') { throw 'open at startup' }
    Assert-IrisOwner $trigger
    $disclosure.Expand()
    $video = '当前目标，影音，clip.y4m'
    $a = '图片，a.png，缩略图已就绪'
    $b = '图片，b.png，缩略图已就绪'
    $current = '当前目标，'
    $null = Get-GalleryItem 1 $video
    if ($disclosure.Current.ExpandCollapseState.ToString() -cne 'Expanded') { throw 'not expanded' }
    Send-ListKey 117
    $null = Get-IrisFocus 'tools' '收起右栏' $false
    Send-ListKey 117
    $null = Get-GalleryItem 1 $video
    Test-GalleryPage
    $null = Get-GalleryItem 1 $video
    Send-ListKey 40
    $roomy = (Get-GalleryItem 2 $a).Current.BoundingRectangle.Height
    Test-IrisStatus 'input-status' $first

    Set-GalleryChoice 'gallery-rows' '列表'
    Test-GalleryChoices @('gallery-all', 'gallery-rows')
    $compact = (Find-IrisNode 'gallery-option-2').Current.BoundingRectangle.Height
    if ($compact -le 0 -or [Math]::Abs($roomy - 2 * $compact) -gt 2) { throw 'density unchanged' }
    # The column stands at the right, so Left makes it wider.
    Test-GalleryWidth 336 $true
    Send-IrisKey 39
    Test-GalleryWidth 320
    Send-IrisKey 37
    Test-GalleryWidth 336
    Send-IrisKey 37
    Test-GalleryWidth 352
    $oldWidth = (Find-IrisNode 'tools-width').GetCurrentPattern($range)
    $oldFilter = (Find-IrisNode 'gallery-option-3').GetCurrentPattern($choice)
    Set-GalleryChoice 'gallery-media' '影音'
    $null = Get-GalleryItem 1 $video $true
    if (Find-IrisNode 'gallery-option-2') { throw 'photo not filtered' }
    Set-GalleryChoice 'gallery-photos' '图片'
    $row = Get-GalleryItem 2 $a $true
    if (Find-IrisNode 'gallery-option-1') { throw 'video not filtered' }
    # A virtual list can retain its first row for measurement. Keep a
    # different visible row to check eviction after jumping to the end.
    $oldRow = (Find-IrisNode 'gallery-option-3').GetCurrentPattern($choice)
    Test-IrisRetired 'projection' { $oldFilter.Select() }

    Send-ListKey 35
    $null = Get-GalleryItem 398 '图片，p398.png，缩略图不可用'
    Test-IrisRetired 'option' { $oldRow.Select() }
    $retry = Get-IrisFocus 'gallery-preview-retry' '重试缩略图' $true
    $oldRetry = $retry.GetCurrentPattern($invoke)
    Move-GalleryFixture 398 $true
    Invoke-IrisButton $retry
    $null = Get-GalleryItem 398 '图片，p398.png，缩略图已就绪'
    Test-IrisStatus 'input-status' $first
    if ((Find-IrisNode 'transport').Current.Name -cne '播放') { throw 'browsing restarted playback' }

    Send-ListKey 38
    $bad = '图片，p397.png，缩略图不可用'
    $null = Get-GalleryItem 397 $bad
    Test-IrisRetired 'retry' { $oldRetry.Invoke() }

    # Row 398 remains visible. Its previously valid cache entry must be
    # rechecked, and old retry controls must stay retired on reselection.
    $revisit = (Find-IrisNode 'gallery-preview-retry').GetCurrentPattern($invoke)
    Move-GalleryFixture 398 $false
    Send-ListKey 40
    $null = Get-GalleryItem 398 '图片，p398.png，缩略图不可用'
    $stale398 = (Find-IrisNode 'gallery-preview-retry').GetCurrentPattern($invoke)
    Move-GalleryFixture 398 $true
    Send-ListKey 38
    $null = Get-GalleryItem 397 $bad
    Test-IrisRetired 'reselection' { $revisit.Invoke() }
    Send-ListKey 40
    $null = Get-GalleryItem 398 '图片，p398.png，缩略图已就绪'
    Test-IrisRetired 'restored' { $stale398.Invoke() }
    Send-ListKey 38
    $null = Get-GalleryItem 397 $bad
    Test-IrisStatus 'input-status' $first
    $oldAttempt = (Find-IrisNode 'gallery-preview-retry').GetCurrentPattern($invoke)
    Send-IrisKey 13
    $failed = '397/398  打开失败  p397.png'
    Test-IrisStatus 'input-status' $failed
    Test-IrisStatus 'media-status' '无法读取这项媒体，请重试或选择其他文件'
    $null = Get-GalleryItem 397 ($current + $bad)
    Test-IrisRetired 'attempt' { $oldAttempt.Invoke() }
    $retry = Find-IrisNode 'gallery-preview-retry'
    if ($retry.Current.Name -cne '重试缩略图' -or (Find-IrisNode 'photo-image') -or
        (Find-IrisNode 'transport')) { throw 'failed file retained previous content' }

    $null = Get-IrisFocus 'media-feedback' '离线反馈' $true
    Send-IrisKey 13
    $page = Get-IrisDialog
    if ($page.Current.AutomationId -cne 'feedback-dialog' -or (Find-IrisNode 'media-feedback')) {
        throw 'wrong report dialog'
    }
    $script:focused = Wait-Iris 'feedback-field' {
        if (Find-IrisNode 'feedback-stop' $page) { return }
        $field = Find-IrisNode 'feedback-field' $page
        if ($field -and $field.Current.HasKeyboardFocus) { $field }
    }
    $value = $script:focused.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).Current
    if ($script:focused.Current.ControlType -ne $types::Edit -or $value.IsReadOnly -or $value.Value -cne '' -or
        (Find-IrisNode 'feedback-selected-details' $page) -or (Find-IrisNode 'feedback-remove' $page) -or
        (Find-IrisNode 'feedback-detach-errors' $page)) {
        throw 'unexpected report contents'
    }
    Write-IrisNode $script:focused 'empty=True focus=True'
    Send-IrisKey 27
    $report = Get-IrisFocus 'media-feedback' '离线反馈' $false
    $oldReport = $report.GetCurrentPattern($invoke)
    $null = Get-GalleryItem 397 ($current + $bad) $true
    Move-GalleryFixture 397 $true
    Send-ListKey 82
    $null = Get-GalleryItem 397 '当前目标，图片，p397.png，缩略图已就绪'
    Test-IrisStatus 'input-status' $failed
    $play = Find-IrisNode 'input-play'
    if ($play.Current.Name -cne '重试' -or $play.Current.ControlType -ne $types::Button -or
        (Find-IrisNode 'gallery-preview-retry')) { throw 'thumbnail retry changed playback' }
    Write-IrisNode $play 'pending'
    Send-IrisKey 13
    Test-GalleryPhoto '397/398  已选媒体  p397.png' '图片，32 × 24 像素'
    $null = Get-GalleryItem 397 '当前目标，图片，p397.png，缩略图已就绪'
    if (Find-IrisNode 'media-feedback') { throw 'stale report control' }
    Test-IrisRetired 'failure-report' { $oldReport.Invoke() }

    Send-ListKey 36
    $null = Get-GalleryItem 2 $a
    if (!(Find-IrisNode 'gallery-option-3')) { throw 'row not remounted' }
    Test-IrisRetired 'reappeared' { $oldRow.Select() }
    Send-IrisKey 13
    $tall = '图片，480 × 2400 像素'
    $second = '2/398  已选媒体  a.png'
    $third = '3/398  已选媒体  b.png'
    Test-GalleryPhoto $second $tall
    $row = Get-GalleryItem 2 ($current + $a)
    $oldList = $row.GetCurrentPattern($choice)
    Test-GalleryToggle 'photo-fit' '适应窗口' 'On'
    $null = Get-IrisFocus 'photo-out' '缩小' $true
    $zoom = Get-IrisTab 'photo-in' '放大'
    $oldZoom = $zoom.GetCurrentPattern($invoke)
    $null = Get-IrisTab 'photo-fit' '适应窗口'
    $null = Get-IrisTab 'photo-actual' '切换实际大小'
    Test-GalleryToggle 'photo-actual' '切换实际大小' 'On' $true
    Test-IrisStatus 'photo-scale' '缩放比例 100%'
    Invoke-IrisButton $zoom
    Test-IrisStatus 'photo-scale' '缩放比例 119%'
    $null = Get-IrisFocus 'photo-out' '缩小' $true
    Send-IrisKey 13
    Test-IrisStatus 'photo-scale' '缩放比例 100%'
    Test-GalleryToggle 'photo-width' '适应宽度，从顶部阅读' 'On' $true
    Test-GalleryToggle 'photo-keep' '翻页保持缩放和位置' 'On' $true

    Open-GalleryMenu
    $switch = Get-IrisFocus 'gallery-filmstrip' '胶片条' $true
    Invoke-IrisButton $switch
    $listing = 'photo-filmstrip'
    $null = Get-GalleryItem 2 ($current + $a)
    if (Find-IrisNode 'gallery-list') { throw 'two gallery lists' }
    Test-IrisRetired 'sidebar' { $oldList.Select() }
    Test-IrisRetired 'width' { $oldWidth.SetValue(320) }
    Send-IrisKey 39
    $null = Get-GalleryItem 3 $b
    Test-IrisStatus 'input-status' $second
    Send-IrisKey 13
    Test-GalleryPhoto $third $tall
    $null = Get-GalleryItem 3 ($current + $b)
    Test-IrisRetired 'zoom' { $oldZoom.Invoke() }
    Test-GalleryToggle 'photo-width' '适应宽度，从顶部阅读' 'On'
    Test-GalleryToggle 'photo-keep' '翻页保持缩放和位置' 'On'

    # Select is browsing. Only Return opens the second occurrence of a.png.
    $duplicate = Find-IrisNode 'gallery-option-4'
    Assert-IrisOwner $duplicate
    $duplicate.GetCurrentPattern($choice).Select()
    $null = Get-GalleryItem 4 $a
    Test-IrisStatus 'input-status' $third
    Send-IrisKey 13
    Test-GalleryPhoto '4/398  已选媒体  a.png' $tall
    $row = Get-GalleryItem 4 ($current + $a)
    $oldOccurrence = (Find-IrisNode 'photo-width').GetCurrentPattern($toggle)
    Test-GalleryToggle 'photo-keep' '翻页保持缩放和位置' 'Off' $true
    $null = Get-GalleryItem 4 ($current + $a) $true
    Send-IrisKey 37
    $null = Get-GalleryItem 3 $b
    Send-IrisKey 37
    $null = Get-GalleryItem 2 $a
    Send-IrisKey 13
    Test-GalleryPhoto $second $tall
    $row = Get-GalleryItem 2 ($current + $a)
    Test-IrisRetired 'occurrence' { $oldOccurrence.Toggle() }
    Test-GalleryToggle 'photo-fit' '适应窗口' 'On'
    Test-GalleryToggle 'photo-keep' '翻页保持缩放和位置' 'Off'
    $oldStrip = $row.GetCurrentPattern($choice)
    Send-ListKey 117
    $null = Get-IrisFocus 'tools' '展开右栏' $false
    Send-ListKey 117
    $null = Get-GalleryItem 2 ($current + $a)

    # End changes the strip selection only. Retry via Tab + Enter and
    # reopen the sidebar at that occurrence without forcing list focus.
    Move-GalleryFixture 398 $false
    Send-ListKey 35
    $null = Get-GalleryItem 398 '图片，p398.png，缩略图不可用'
    $retry = Get-IrisTab 'gallery-preview-retry' '重试缩略图'
    $oldStripRetry = $retry.GetCurrentPattern($invoke)
    Move-GalleryFixture 398 $true
    Send-IrisKey 13
    $row = Get-GalleryItem 398 '图片，p398.png，缩略图已就绪'
    Test-IrisRetired 'strip-retry' { $oldStripRetry.Invoke() }
    Test-IrisStatus 'input-status' $second
    $stripEnd = $row.GetCurrentPattern($choice)
    Send-IrisKey 27
    $trigger = Get-IrisFocus 'tools' '展开右栏' $false
    if (Find-IrisNode 'photo-filmstrip') { throw 'strip still exposed' }
    $disclosure = $trigger.GetCurrentPattern($expand)
    Assert-IrisOwner $trigger
    $disclosure.Expand()
    $listing = 'gallery-list'
    $null = Get-GalleryItem 398 '图片，p398.png，缩略图已就绪'
    Test-IrisRetired 'strip-end' { $stripEnd.Select() }
    Send-ListKey 36
    $null = Get-GalleryItem 2 ($current + $a)
    Test-IrisRetired 'strip' { $oldStrip.Select() }
    Test-GalleryWidth 352
    Test-GalleryChoices @('gallery-photos', 'gallery-rows')
    Assert-IrisOwner $trigger
    $disclosure.Collapse()
    $pause = Get-IrisFocus 'tools' '展开右栏' $false
    if ((Find-IrisNode 'gallery-list') -or $disclosure.Current.ExpandCollapseState.ToString() -cne 'Collapsed') {
        throw 'sidebar still visible'
    }
    Test-IrisStatus 'input-status' $second
"""


def helper():
    source = profile.helper()
    marker = "\n'@\n\n    function Wait-Iris"
    if source.count(marker) != 1 or source.count(profile.PROFILE) != 1:
        raise RuntimeError("unrecognized Windows UIA helper")
    return source.replace(marker, LIST_KEYS + marker).replace(profile.PROFILE, GALLERY)


def expected():
    def button(control, title, state="focus=True"):
        return f"{control} ControlType.Button {title} {state}"

    def status(label, control="input-status"):
        return f"{control} ControlType.StatusBar {label} observed"

    def item(index, label, strip=False):
        view = "photo-filmstrip" if strip else "gallery-list"
        return f"gallery-option-{index} ControlType.ListItem {label} {view} selected=True focus=True"

    def width(n):
        return f"tools-width ControlType.Slider 内容栏宽度 width={n}"

    first = status("1/398  已选媒体  clip.y4m")
    second = status("2/398  已选媒体  a.png")
    third = status("3/398  已选媒体  b.png")
    failure = status("397/398  打开失败  p397.png")
    trigger = button("tools", "展开右栏")
    shown = button("tools", "收起右栏")
    video = item(1, "当前目标，影音，clip.y4m")
    a, b = "图片，a.png，缩略图已就绪", "图片，b.png，缩略图已就绪"
    current = "当前目标，"
    missing = "图片，p397.png，缩略图不可用"
    missing_end = "图片，p398.png，缩略图不可用"
    ready_end = "图片，p398.png，缩略图已就绪"
    restored = item(397, "当前目标，图片，p397.png，缩略图已就绪")
    tall = "photo-image ControlType.Image 图片，480 × 2400 像素 loaded"
    actual = status("缩放比例 100%", "photo-scale")
    menu = [button("gallery-more", "列表选项"), "dialog ControlType.Window 列表选项 background=hidden"]

    def choose(identity, label):
        return [*menu, button(identity, label)]

    def choices(*names):
        return [*menu, menu[0], "choices " + " ".join("gallery-" + name for name in names)]

    keep = button("photo-keep", "翻页保持缩放和位置", "toggle=On")
    reset = button("photo-keep", "翻页保持缩放和位置", "toggle=Off")
    fit = button("photo-fit", "适应窗口", "toggle=On")
    read = button("photo-width", "适应宽度，从顶部阅读", "toggle=On")
    return [
        button("transport", "暂停"), button("transport", "播放"), first, trigger, video, shown, video,
        first, video, item(2, a), first, *choose("gallery-rows", "列表"),
        *choices("all", "rows"), width(336), width(320), width(336), width(352),
        *choose("gallery-media", "影音"), video, *choose("gallery-photos", "图片"), item(2, a),
        "retired projection rejected", item(398, missing_end), "retired option rejected",
        button("gallery-preview-retry", "重试缩略图"), item(398, ready_end), first,
        item(397, missing), "retired retry rejected", item(398, missing_end), item(397, missing),
        "retired reselection rejected", item(398, ready_end), "retired restored rejected",
        item(397, missing), first, failure,
        status("无法读取这项媒体，请重试或选择其他文件", "media-status"), item(397, current + missing),
        "retired attempt rejected", button("media-feedback", "离线反馈"),
        "dialog ControlType.Window 帮助与离线反馈 background=hidden",
        "feedback-field ControlType.Edit 反馈内容 empty=True focus=True",
        button("media-feedback", "离线反馈"), item(397, current + missing),
        restored, failure, button("input-play", "重试", "pending"),
        status("397/398  已选媒体  p397.png"),
        "photo-image ControlType.Image 图片，32 × 24 像素 loaded", restored, "retired failure-report rejected",
        item(2, a), "retired reappeared rejected", second, tall, item(2, current + a), fit,
        button("photo-out", "缩小"),
        button("photo-in", "放大"), button("photo-fit", "适应窗口"),
        button("photo-actual", "切换实际大小"), button("photo-actual", "切换实际大小", "toggle=On"),
        actual, status("缩放比例 119%", "photo-scale"), button("photo-out", "缩小"), actual, read, keep,
        *choose("gallery-filmstrip", "胶片条"), item(2, current + a, True),
        "retired sidebar rejected", "retired width rejected", item(3, b, True), second, third, tall,
        item(3, current + b, True), "retired zoom rejected", read, keep, item(4, a, True), third,
        status("4/398  已选媒体  a.png"), tall, item(4, current + a, True), reset, item(4, current + a, True),
        item(3, b, True), item(2, a, True), second, tall, item(2, current + a, True),
        "retired occurrence rejected", fit, reset, trigger, item(2, current + a, True),
        item(398, missing_end, True), button("gallery-preview-retry", "重试缩略图"), item(398, ready_end, True),
        "retired strip-retry rejected", second, trigger,
        item(398, ready_end), "retired strip-end rejected",
        item(2, current + a), "retired strip rejected", width(352), *choices("photos", "rows"), trigger, second,
        "nodes removed",
    ]


def validate(pid, output):
    rows = output.splitlines()
    wanted = expected()
    if len(rows) != len(wanted):
        raise RuntimeError("incomplete gallery observations")
    for index, (row, value) in enumerate(zip(rows, wanted, strict=True), 1):
        if row != f"{pid} {value}":
            raise RuntimeError(f"unexpected gallery observation {index}")


def album_files(root):
    # Moving a file away and back can change the parent directory timestamp.
    files = profile._snapshot(root / "album")
    files.pop(Path("."))
    return files


def run(binary: Path):
    if sys.platform != "win32":
        raise RuntimeError("gallery UIA requires an idle visible Windows desktop")
    binary = binary.resolve(strict=True)
    script = helper()
    with tempfile.TemporaryDirectory(prefix="iris-gallery-uia-") as temp:
        root = Path(temp).resolve()
        env = profile.base.environment("windows", root, os.environ)
        shell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        inputs = make_album(root)
        before = album_files(root)
        player = subprocess.Popen([binary, "--", *inputs], cwd=root, env=env, stdin=subprocess.DEVNULL,
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            output = profile._command(
                [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", script], root,
                dict(env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_M2="1"), 90,
            )
            if player.wait(timeout=3):
                raise RuntimeError("gallery player did not exit normally")
            validate(player.pid, output)
            if any(root.glob("iris-next-dev-*")):
                raise RuntimeError("temporary player profile still present")
            if album_files(root) != before:
                raise RuntimeError("gallery inputs changed")
        except subprocess.TimeoutExpired:
            raise RuntimeError("gallery player timed out") from None
        finally:
            if player.poll() is None:
                player.kill()
                player.wait(timeout=5)
    print("Verified Windows gallery UIA selection, filmstrip, zoom, stale controls and missing-file recovery")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, type=Path, help="Iris Next executable")
    try:
        run(parser.parse_args().bin)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Gallery UIA launch or cleanup failed ({type(error).__name__})")
