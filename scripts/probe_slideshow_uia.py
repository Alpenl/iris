"""Check a selected slideshow in an ordinary Iris window on an idle Windows desktop.

Use only our own five temporary inputs and foreground process. Reuse the
animation probe's guarded, single composited point. Never save a screenshot,
invoke the file picker or send global keys. UIA does not verify narration.
"""
import argparse
import os
from pathlib import Path
import re
import secrets
import struct
import subprocess
import sys
import tempfile
import zlib

if __package__:
    from . import probe_animation_uia as animation
    from . import probe_photo_window as photo
else:
    import probe_animation_uia as animation
    import probe_photo_window as photo


def make_inputs(root, nonce):
    if not re.fullmatch("[0-9a-f]{8}", nonce):
        raise RuntimeError("invalid slideshow probe identity")
    media = root / "media"
    media.mkdir()
    header = photo._chunk(b"IHDR", struct.pack(">2I5B", 192, 128, 8, 2, 0, 0, 0))
    # The video is inside the marked range. Magenta is outside it and
    # must remain reachable using ordinary Page Down after the show ends.
    paths = []
    for name in ("R", "clip", "G", "B", "M"):
        suffix = "y4m" if name == "clip" else "png"
        path = media / f"{name}-{nonce}.{suffix}"
        if name == "clip":
            animation.profile.base.write_clip(path)
        else:
            image = zlib.compress((b"\0" + bytes(photo.RGB[name]) * 192) * 128)
            with path.open("xb") as stream:
                stream.write(b"\x89PNG\r\n\x1a\n" + header + photo._chunk(b"IDAT", image) + photo._chunk(b"IEND", b""))
        paths.append(path.relative_to(root))
    return paths


SLIDESHOW = r"""
    $nonce = $env:IRIS_UIA_SLIDES
    if ($nonce -cnotmatch '^[0-9a-f]{8}$') { throw 'invalid fixture identity' }
    $red = '1/5  已选媒体  R-' + $nonce + '.png'
    $green = '3/5  已选媒体  G-' + $nonce + '.png'
    $blue = '4/5  已选媒体  B-' + $nonce + '.png'
    $magenta = '5/5  已选媒体  M-' + $nonce + '.png'
    $one = '1/3 · 轮播'
    $two = '2/3 · 轮播'
    $three = '3/3 · 轮播'
    $paused = '2/3 · 轮播已暂停'
    $seconds = '更改每张照片的停留秒数 · '

    # IDs and phases are fixed by this scenario. Never report any name,
    # path, provider message, raw pixel or automation ID read from a node.
    function Get-SlidePattern($id, $button, $pattern) {
        $script:stage = $id + '-owner'
        Assert-IrisOwner $button
        $info = $button.Current
        $script:stage = $id + '-target'
        if ($info.AutomationId -cne $id -or $info.ControlType -ne $types::Button) {
            throw 'unexpected target'
        }
        $script:stage = $id + '-state'
        if (!$info.IsEnabled -or !$info.HasKeyboardFocus) { throw 'button not ready' }
        $script:stage = $id + '-pattern'
        return $button.GetCurrentPattern($pattern)
    }

    function Invoke-SlideButton($id, $button) {
        $action = Get-SlidePattern $id $button $invoke
        $script:stage = $id + '-invoke'
        Assert-IrisOwner $button
        $action.Invoke()
    }

    function Read-Color($image) {
        Assert-IrisOwner $image
        $info = $image.Current
        if (!$script:foreground -or $info.ControlType -ne $types::Image -or
            $info.AutomationId -cne 'photo-image' -or $info.IsOffscreen -or
            $info.Name -cne '图片，192 × 128 像素') { throw 'wrong picture' }
        $outer = $window.Current.BoundingRectangle
        $area = $info.BoundingRectangle
        if ($area.Width -lt 16 -or $area.Height -lt 16 -or $outer.Width -le 0 -or $outer.Height -le 0) {
            throw 'empty image bounds'
        }
        $x = ($area.Left + $area.Width / 2 - $outer.Left) / $outer.Width
        $y = ($area.Top + $area.Height / 2 - $outer.Top) / $outer.Height
        $result = [IrisProbe.Window]::PictureColor($handle, $player.Id, $x, $y)
        if ($result -cnotin 'R','G','B','M','?') {
            $script:stage = $script:stage + '-' + $result
            throw 'unavailable picture sample'
        }
        return $result
    }

    function Get-Slide($title, $expected) {
        Test-IrisStatus 'input-status' $title
        if ((Find-IrisNode 'input-play') -or (Find-IrisNode 'transport') -or
            (Find-IrisNode 'position') -or (Find-IrisNode 'photo-animation')) { throw 'not a still' }
        $image = Wait-Iris 'photo-image' { Find-IrisNode 'photo-image' }
        Write-IrisNode $image 'observed'
        $visible = Wait-Iris 'photo-image-presented' {
            $color = Read-Color $image
            if ($color -ceq $expected) { $color }
        }
        $script:confirmed = $visible
        [Console]::WriteLine(('{0} visible {1}' -f $player.Id, $visible))
        return $image
    }

    function Test-NoSlideshow {
        foreach ($id in 'slides-status','slides-previous','slides-pause','slides-next',
                          'slides-interval','slides-stop','slides-start','slides-mark','slides-shuffle',
                          'slides-range','gallery-list') {
            if (Find-IrisNode $id) { throw 'slideshow still mounted' }
        }
    }

    # Use the same stopwatch before dispatch and while looking for the next
    # UIA occurrence. No retry of a key or click, no polling of the old pixels
    # after the command has opened a new file.
    function Watch-Still($phase, $watch, $duration, $image, $title, $position) {
        $script:stage = 'photo-image-hold'
        $file = Find-IrisNode 'input-status'
        $state = Find-IrisNode 'slides-status'
        do {
            Assert-IrisOwner $script:focused
            Assert-IrisOwner $file
            if (!$script:focused.Current.HasKeyboardFocus -or !$script:focused.Current.IsEnabled) {
                $script:stage = 'button-focus'
                throw 'focus changed'
            }
            if ($file.Current.Name -cne $title -or $file.Current.ControlType -ne $types::StatusBar) {
                $script:stage = 'input-status-change'
                throw 'selection changed'
            }
            if ($position) {
                Assert-IrisOwner $state
                if ($state.Current.ControlType -ne $types::StatusBar -or $state.Current.Name -cne $position) {
                    $script:stage = 'slides-status-change'
                    throw 'slideshow position changed'
                }
            } elseif ($state -or (Find-IrisNode 'slides-status') -or (Find-IrisNode 'slides-pause')) {
                $script:stage = 'slides-status-restarted'
                throw 'slideshow restarted'
            }
            $sample = Read-Color $image
            if ($sample -cne $script:confirmed) { throw 'unexpected color change' }
            $at = $watch.ElapsedMilliseconds
            [Console]::WriteLine(('{0} sample {1} {2} {3}' -f $player.Id, $phase, $at, $sample))
            if ($at -ge $duration) { break }
            Start-Sleep -Milliseconds 90
        } while ($true)
        [Console]::WriteLine(('{0} end {1}' -f $player.Id, $phase))
    }

    function Wait-Advance($phase, $watch, $from, $to) {
        $script:stage = 'slides-status-advance'
        $last = $watch.ElapsedMilliseconds
        do {
            $position = Find-IrisNode 'slides-status'
            if (!$position -or $position.Current.ControlType -ne $types::StatusBar) {
                throw 'missing position'
            }
            $label = $position.Current.Name
            $at = $watch.ElapsedMilliseconds
            if ($at - $last -gt 350) { throw 'lost transition coverage' }
            if ($label -ceq $to) {
                [Console]::WriteLine(('{0} change {1} {2} {3}' -f $player.Id, $phase, $last, $at))
                Test-IrisStatus 'slides-status' $to
                return
            }
            if ($label -cne $from) { throw 'unexpected position' }
            $last = $at
            Start-Sleep -Milliseconds 60
        } while ($last -lt 6700)
        throw 'slideshow stalled'
    }

    # Validate the nonce-bound input before the sole initial UIA focus move.
    $script:segment = 'setup'
    $null = Wait-Iris 'input-status-fixture' {
        $item = Find-IrisNode 'input-status'
        $item -and $item.Current.ControlType -eq $types::StatusBar -and $item.Current.Name -ceq $red
    }
    $trigger = Get-IrisFocus 'tools' '展开右栏' $true
    Test-NoSlideshow
    $null = Get-Slide $red 'R'
    # The gallery trigger exposes ExpandCollapse, not Invoke.
    $expand = [System.Windows.Automation.ExpandCollapsePattern]::Pattern
    $disclosure = Get-SlidePattern 'tools' $trigger $expand
    $script:stage = 'gallery-initial'
    $state = $disclosure.Current.ExpandCollapseState.ToString()
    if ($state -cne 'Collapsed') { throw 'gallery already open' }
    Write-IrisNode $trigger ('state=' + $state)
    $script:stage = 'gallery-expand'
    Assert-IrisOwner $trigger
    $disclosure.Expand()
    $menu = Get-IrisFocus 'gallery-more' '列表选项' $true
    $script:stage = 'gallery-expanded'
    $state = $disclosure.Current.ExpandCollapseState.ToString()
    if ($state -cne 'Expanded') { throw 'gallery did not expand' }
    Write-IrisNode $trigger ('state=' + $state)
    Invoke-SlideButton 'gallery-more' $menu
    $rows = Get-IrisFocus 'gallery-rows' '列表' $true
    Invoke-SlideButton 'gallery-rows' $rows
    $null = Get-IrisFocus 'gallery-more' '列表选项' $false
    $null = Get-IrisFocus 'slides-interval' ($seconds + '5') $true
    $script:segment = 'mark-first'
    $mark = Get-IrisFocus 'slides-mark' '将选中照片设为轮播起点' $true
    Invoke-SlideButton 'slides-mark' $mark
    Test-IrisStatus 'slides-range' '轮播起点 1 …'
    $script:stage = 'slides-start-disabled'
    $blocked = Find-IrisNode 'slides-start'
    if (!$blocked -or $blocked.Current.ControlType -ne $types::Button) { throw 'missing disabled action' }
    Write-IrisNode $blocked 'unavailable' $true

    $script:segment = 'mark-last'
    $script:stage = 'gallery-list-check'
    $choice = [System.Windows.Automation.SelectionItemPattern]::Pattern
    $list = Find-IrisNode 'gallery-list'
    if (!$list -or $list.Current.ControlType -ne $types::List) { throw 'missing gallery list' }
    $label = '图片，B-' + $nonce + '.png，缩略图已就绪'
    $lastRow = Wait-Iris 'gallery-option-4-lookup' {
        $item = Find-IrisNode 'gallery-option-4' $list
        if ($item -and $item.Current.ControlType -eq $types::ListItem -and $item.Current.Name -ceq $label) { $item }
    }
    Assert-IrisOwner $lastRow
    $script:stage = 'gallery-option-4-pattern'
    $selection = $lastRow.GetCurrentPattern($choice)
    $script:stage = 'gallery-option-4-select'
    Assert-IrisOwner $lastRow
    $selection.Select()
    $selected = Wait-Iris 'gallery-option-4-selected' {
        $item = Find-IrisNode 'gallery-option-4' $list
        if ($item -and $item.Current.Name -ceq $label -and $item.Current.HasKeyboardFocus -and
            $item.GetCurrentPattern($choice).Current.IsSelected) { $item }
    }
    Write-IrisNode $selected 'selected'
    Test-IrisStatus 'input-status' $red
    $mark = Get-IrisFocus 'slides-mark' '将选中照片设为终点，重复选择起点可取消' $true
    Invoke-SlideButton 'slides-mark' $mark
    Test-IrisStatus 'slides-range' '轮播选区 1–4'
    $script:segment = 'first'
    $start = Get-IrisFocus 'slides-start' '按队列顺序轮播照片' $true
    $oldStart = Get-SlidePattern 'slides-start' $start $invoke
    $script:stage = 'slides-start-enter'
    $clock = [Diagnostics.Stopwatch]::StartNew()
    Send-IrisKey 13
    Test-IrisStatus 'slides-status' $one
    $trigger = Get-IrisFocus 'tools' '收起右栏' $true
    $disclosure = Get-SlidePattern 'tools' $trigger $expand
    $disclosure.Collapse()
    $null = Wait-Iris 'gallery-hidden' { !(Find-IrisNode 'gallery-list') }
    $script:stage = 'gallery-collapsed'
    $state = $disclosure.Current.ExpandCollapseState.ToString()
    if ($state -cne 'Collapsed') { throw 'gallery did not close' }
    Write-IrisNode $trigger ('state=' + $state)
    Test-IrisRetired 'setup' { $oldStart.Invoke() }
    $image = Get-Slide $red 'R'
    $pause = Get-IrisFocus 'slides-pause' '暂停轮播' $true
    Watch-Still 'first' $clock 4300 $image $red $one
    Wait-Advance 'first' $clock $one $two
    $old = $image
    $image = Get-Slide $green 'G'
    Test-IrisRetired 'red' { $null = $old.GetCurrentPropertyValue($element::NameProperty) }
    $pause = Get-IrisFocus 'slides-pause' '暂停轮播' $false
    $script:segment = 'pause'
    $oldPause = Get-SlidePattern 'slides-pause' $pause $invoke
    Invoke-SlideButton 'slides-pause' $pause
    $resume = Get-IrisFocus 'slides-pause' '继续轮播' $false
    Test-IrisStatus 'slides-status' $paused
    Watch-Still 'paused' ([Diagnostics.Stopwatch]::StartNew()) 5500 $image $green $paused
    $interval = Get-IrisFocus 'slides-interval' ($seconds + '5') $true
    foreach ($delay in '10','30','3') {
        $script:segment = 'interval-' + $delay
        Invoke-SlideButton 'slides-interval' $interval
        $interval = Get-IrisFocus 'slides-interval' ($seconds + $delay) $false
    }
    $oldInterval = Get-SlidePattern 'slides-interval' $interval $invoke
    $script:segment = 'adjusted'
    $resume = Get-IrisFocus 'slides-pause' '继续轮播' $true
    Test-IrisStatus 'slides-status' $paused
    Watch-Still 'adjusted' ([Diagnostics.Stopwatch]::StartNew()) 3500 $image $green $paused
    $script:segment = 'resumed'
    $script:stage = 'slides-pause-enter'
    $clock = [Diagnostics.Stopwatch]::StartNew()
    Send-IrisKey 13
    $pause = Get-IrisFocus 'slides-pause' '暂停轮播' $false
    Test-IrisStatus 'slides-status' $two
    Watch-Still 'resumed' $clock 2400 $image $green $two
    Wait-Advance 'resumed' $clock $two $three
    $old = $image
    $image = Get-Slide $blue 'B'
    Test-IrisRetired 'green' { $null = $old.GetCurrentPropertyValue($element::NameProperty) }
    $previous = Get-IrisFocus 'slides-previous' '轮播上一张' $true
    $oldPrevious = Get-SlidePattern 'slides-previous' $previous $invoke
    $next = Get-IrisFocus 'slides-next' '轮播下一张' $true
    Watch-Still 'before' ([Diagnostics.Stopwatch]::StartNew()) 1100 $image $blue $three
    # Manual Next wraps to the first marked item, excluding the magenta
    # photo. Its entire new interval must outlive the old blue deadline.
    $old = $image
    $script:segment = 'manual'
    $clock = [Diagnostics.Stopwatch]::StartNew()
    Invoke-SlideButton 'slides-next' $next
    Test-IrisStatus 'slides-status' $one
    $image = Get-Slide $red 'R'
    Test-IrisRetired 'blue' { $null = $old.GetCurrentPropertyValue($element::NameProperty) }
    $next = Get-IrisFocus 'slides-next' '轮播下一张' $false
    Watch-Still 'manual' $clock 2400 $image $red $one
    Wait-Advance 'manual' $clock $one $two
    $old = $image
    $image = Get-Slide $green 'G'
    Test-IrisRetired 'wrap' { $null = $old.GetCurrentPropertyValue($element::NameProperty) }
    $next = Get-IrisFocus 'slides-next' '轮播下一张' $false
    $script:segment = 'stop'
    $oldNext = Get-SlidePattern 'slides-next' $next $invoke
    $stop = Get-IrisFocus 'slides-stop' '结束轮播' $true
    $oldStop = Get-SlidePattern 'slides-stop' $stop $invoke
    $oldStatus = Find-IrisNode 'slides-status'
    Invoke-SlideButton 'slides-stop' $stop
    $null = Wait-Iris 'stopped' { !(Find-IrisNode 'slides-status') }
    Test-NoSlideshow
    Test-IrisRetired 'stop' { $oldStop.Invoke() }
    Test-IrisRetired 'pause' { $oldPause.Invoke() }
    Test-IrisRetired 'next' { $oldNext.Invoke() }
    Test-IrisRetired 'previous' { $oldPrevious.Invoke() }
    Test-IrisRetired 'interval' { $oldInterval.Invoke() }
    Test-IrisRetired 'status' { $null = $oldStatus.GetCurrentPropertyValue($element::NameProperty) }
    $image = Get-Slide $green 'G'
    $null = Get-IrisFocus 'photo-in' '放大' $true
    Watch-Still 'stopped' ([Diagnostics.Stopwatch]::StartNew()) 3500 $image $green $null
    $script:segment = 'page-blue'
    $script:stage = 'photo-in-pagedown'
    Send-IrisKey 34
    $null = Get-Slide $blue 'B'
    $null = Get-IrisFocus 'photo-in' '放大' $true
    $script:segment = 'page-final'
    $script:stage = 'photo-in-pagedown'
    Send-IrisKey 34
    $null = Get-Slide $magenta 'M'
    Test-NoSlideshow
    $pause = Get-IrisFocus 'photo-in' '放大' $true
"""


def helper():
    source = animation.helper()
    first = "if (!$script:foreground -and $id -ne 'photo-animation')"
    if (not animation.ANIMATION or not animation.PIXEL
            or any(source.count(part) != 1 for part in (first, animation.PIXEL, animation.ANIMATION))):
        raise RuntimeError("unrecognized animation UIA host")
    source = source.replace(first, "if (!$script:foreground -and $id -ne 'tools')")
    catch = "\n} catch {\n    [Console]::Error.WriteLine(('UIA {0} line {1} {2}'"
    if source.count(catch) != 1:
        raise RuntimeError("unrecognized UIA error boundary")
    report = catch.replace("    [Console]", "    if ($script:segment) { $stage = $script:segment + '-' + $stage }\n    [Console]")
    return source.replace(animation.ANIMATION, SLIDESHOW).replace(catch, report)


def _watch(lines, pid, phase, color, through, *, first=350, interval=None):
    last = None
    for row in lines:
        if row == f"{pid} end {phase}":
            break
        found = re.fullmatch(rf"{pid} sample {phase} ([0-9]{{1,4}}) {color}", row)
        if not found:
            raise RuntimeError(f"unexpected {phase} picture")
        ms = int(found[1])
        if (last is None and ms > first) or (last is not None and not 0 < ms - last <= 350):
            raise RuntimeError(f"incomplete {phase} coverage")
        if last is not None and last >= through:
            raise RuntimeError(f"extra {phase} samples")
        last = ms
    else:
        raise RuntimeError(f"missing {phase} observations")
    if last is None or not through <= last <= through + 350:
        raise RuntimeError(f"short {phase} observation")
    if interval is None:
        return
    match = re.fullmatch(rf"{pid} change {phase} ([0-9]{{1,4}}) ([0-9]{{1,4}})", next(lines, ""))
    if not match:
        raise RuntimeError(f"missing {phase} transition")
    previous, changed = map(int, match.groups())
    # Timed from immediately before the directed key/click. The real slide
    # alarm starts no sooner than this, including after a manual change.
    if (previous < last or not 0 < changed - previous <= 350
            or not interval <= changed <= interval + 1500):
        raise RuntimeError(f"wrong {phase} transition time")


def validate(pid, nonce, output):
    if type(pid) is not int or pid <= 0 or not re.fullmatch("[0-9a-f]{8}", nonce):
        raise RuntimeError("invalid slideshow observation identity")
    lines = iter(output.splitlines())

    def expect(row):
        if next(lines, None) != f"{pid} {row}":
            raise RuntimeError(f"unexpected slideshow observation for {row.split()[0]}")

    def button(name, label):
        expect(f"{name} ControlType.Button {label} focus=True")

    def picture(slot, color):
        expect(f"input-status ControlType.StatusBar {slot}/5  已选媒体  {color}-{nonce}.png observed")
        expect("photo-image ControlType.Image 图片，192 × 128 像素 observed")
        expect(f"visible {color}")

    def interval(seconds):
        button("slides-interval", f"更改每张照片的停留秒数 · {seconds}")

    button("tools", "展开右栏")
    picture(1, "R")
    expect("tools ControlType.Button 展开右栏 state=Collapsed")
    button("gallery-more", "列表选项")
    expect("tools ControlType.Button 收起右栏 state=Expanded")
    button("gallery-rows", "列表")
    button("gallery-more", "列表选项")
    interval(5)
    button("slides-mark", "将选中照片设为轮播起点")
    expect("slides-range ControlType.StatusBar 轮播起点 1 … observed")
    expect("slides-start ControlType.Button 按队列顺序轮播照片 unavailable")
    expect(f"gallery-option-4 ControlType.ListItem 图片，B-{nonce}.png，缩略图已就绪 selected")
    expect(f"input-status ControlType.StatusBar 1/5  已选媒体  R-{nonce}.png observed")
    button("slides-mark", "将选中照片设为终点，重复选择起点可取消")
    expect("slides-range ControlType.StatusBar 轮播选区 1–4 observed")
    button("slides-start", "按队列顺序轮播照片")
    expect("slides-status ControlType.StatusBar 1/3 · 轮播 observed")
    button("tools", "收起右栏")
    expect("tools ControlType.Button 展开右栏 state=Collapsed")
    expect("retired setup rejected")
    picture(1, "R")
    button("slides-pause", "暂停轮播")
    _watch(lines, pid, "first", "R", 4300, first=1800, interval=5000)
    expect("slides-status ControlType.StatusBar 2/3 · 轮播 observed")
    picture(3, "G")
    expect("retired red rejected")
    button("slides-pause", "暂停轮播")
    button("slides-pause", "继续轮播")
    expect("slides-status ControlType.StatusBar 2/3 · 轮播已暂停 observed")
    _watch(lines, pid, "paused", "G", 5500)
    for seconds in (5, 10, 30, 3):
        interval(seconds)
    button("slides-pause", "继续轮播")
    expect("slides-status ControlType.StatusBar 2/3 · 轮播已暂停 observed")
    _watch(lines, pid, "adjusted", "G", 3500)
    button("slides-pause", "暂停轮播")
    expect("slides-status ControlType.StatusBar 2/3 · 轮播 observed")
    _watch(lines, pid, "resumed", "G", 2400, first=800, interval=3000)
    expect("slides-status ControlType.StatusBar 3/3 · 轮播 observed")
    picture(4, "B")
    expect("retired green rejected")
    button("slides-previous", "轮播上一张")
    button("slides-next", "轮播下一张")
    _watch(lines, pid, "before", "B", 1100)
    expect("slides-status ControlType.StatusBar 1/3 · 轮播 observed")
    picture(1, "R")
    expect("retired blue rejected")
    button("slides-next", "轮播下一张")
    _watch(lines, pid, "manual", "R", 2400, first=1100, interval=3000)
    expect("slides-status ControlType.StatusBar 2/3 · 轮播 observed")
    picture(3, "G")
    expect("retired wrap rejected")
    button("slides-next", "轮播下一张")
    button("slides-stop", "结束轮播")
    for node in ("stop", "pause", "next", "previous", "interval", "status"):
        expect(f"retired {node} rejected")
    picture(3, "G")
    button("photo-in", "放大")
    _watch(lines, pid, "stopped", "G", 3500)
    for slot, color in ((4, "B"), (5, "M")):
        picture(slot, color)
        button("photo-in", "放大")
    expect("nodes removed")
    if next(lines, None) is not None:
        raise RuntimeError("extra slideshow observations")


def run(binary: Path):
    if sys.platform != "win32":
        raise RuntimeError("slideshow UIA requires an idle visible Windows desktop")
    binary = binary.resolve(strict=True)
    script = helper()
    profile = animation.profile
    with tempfile.TemporaryDirectory(prefix="iris-slideshow-uia-") as temp:
        root = Path(temp).resolve()
        env = profile.base.environment("windows", root, os.environ)
        if not env.get("SYSTEMROOT"):
            raise RuntimeError("Windows system directory unavailable")
        profile.base.require_ordinary(binary, root, env)
        shell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        nonce = secrets.token_hex(4)
        inputs = make_inputs(root, nonce)
        before = profile._snapshot(root / "media")
        player = subprocess.Popen([binary, "--", *inputs], cwd=root, env=env, stdin=subprocess.DEVNULL,
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            output = profile._command(
                [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", script], root,
                dict(env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_M2="1", IRIS_UIA_SLIDES=nonce), 90,
            )
            if player.wait(timeout=3):
                raise RuntimeError("slideshow player did not exit normally")
            validate(player.pid, nonce, output)
            if any(root.glob("iris-next-dev-*")):
                raise RuntimeError("temporary player profile still present")
            if profile._snapshot(root / "media") != before:
                raise RuntimeError("slideshow inputs changed")
        except subprocess.TimeoutExpired:
            raise RuntimeError("slideshow player timed out") from None
        finally:
            if player.poll() is None:
                player.kill()
                player.wait(timeout=5)
    print("Verified Windows slideshow UIA range, RGB sequence, pause, interval, manual restart, stop and ordinary paging")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, type=Path, help="ordinary Iris Next executable")
    try:
        run(parser.parse_args().bin)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Slideshow UIA launch or cleanup failed ({type(error).__name__})")
