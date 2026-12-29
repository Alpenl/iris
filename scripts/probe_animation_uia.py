"""Probe animated pictures in one ordinary Iris window on an idle Windows desktop.

UIA and directed Enter/Page Down messages use only the launched PID and its
foreground HWND. Check one synthetic color at the verified client point in the
composited output. Never capture an area or save pixels. This checks the UIA tree, not narration.
"""
import argparse
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile

if __package__:
    from . import photo_animation as fixtures
    from . import probe_profile_uia as profile
else:
    import photo_animation as fixtures
    import probe_profile_uia as profile


def make_inputs(root, nonce):
    if not re.fullmatch("[0-9a-f]{8}", nonce):
        raise RuntimeError("invalid animation probe identity")
    directory = root / "media"
    directory.mkdir()
    motion = directory / f"motion-{nonce}.gif"
    still = directory / f"still-{nonce}.png"
    data = fixtures._gif()
    # The older fixture plays once. Keep its exact RGB planes and delays,
    # adding an explicit infinite repeat after the global color table.
    if (data[:6] != b"GIF89a" or not data[10] & 0x80 or b"NETSCAPE2.0" in data
            or fixtures.SIZE != (192, 128) or fixtures.HOLDS != (750, 650, 800)):
        raise RuntimeError("unexpected animation fixture")
    offset = 13 + 3 * (2 << (data[10] & 7))
    if data[offset:offset + 3] != b"\x21\xf9\x04":
        raise RuntimeError("unexpected GIF block")
    with motion.open("xb") as stream:
        stream.write(data[:offset] + b"\x21\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00" + data[offset:])
    with still.open("xb") as stream:
        stream.write(fixtures._png(False))
    return [path.relative_to(root) for path in (motion, still, motion)]


# Extend the existing private Add-Type class. Validate ownership and
# occlusion around every one-pixel read. A blank/unsupported DC cannot pass.
PIXEL = r"""
[StructLayout(LayoutKind.Sequential)]
struct Point { public int X, Y; }
[StructLayout(LayoutKind.Sequential)]
struct Rect { public int Left, Top, Right, Bottom; }
[DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr hwnd, out Rect r);
[DllImport("user32.dll")] static extern bool GetClientRect(IntPtr hwnd, out Rect r);
[DllImport("user32.dll")] static extern bool ScreenToClient(IntPtr hwnd, ref Point p);
[DllImport("user32.dll")] static extern IntPtr WindowFromPoint(Point point);
[DllImport("user32.dll")] static extern IntPtr GetDC(IntPtr hwnd);
[DllImport("user32.dll")] static extern int ReleaseDC(IntPtr hwnd, IntPtr dc);
[DllImport("gdi32.dll")] static extern uint GetPixel(IntPtr dc, int x, int y);

static string CheckPoint(IntPtr hwnd, int pid, Rect outer, Rect client, Point point, Point local) {
    Rect current;
    if (!Active(hwnd, pid)) return "foreground";
    if (!GetWindowRect(hwnd, out current) || !current.Equals(outer)) return "window-moved";
    if (!GetClientRect(hwnd, out current) || !current.Equals(client)) return "client-moved";
    Point mapped = point;
    if (!ScreenToClient(hwnd, ref mapped) || !mapped.Equals(local)) return "mapping";
    if (mapped.X < current.Left || mapped.Y < current.Top ||
        mapped.X >= current.Right || mapped.Y >= current.Bottom) return "outside";
    if (WindowFromPoint(point) != hwnd) return "covered";
    return Active(hwnd, pid) ? null : "foreground";
}

public static string PictureColor(IntPtr hwnd, int pid, double x, double y) {
    Rect outer, client;
    if (!(x > 0 && x < 1 && y > 0 && y < 1)) return "ratio";
    if (!Active(hwnd, pid)) return "foreground";
    if (!GetWindowRect(hwnd, out outer)) return "window-rect";
    if (!GetClientRect(hwnd, out client)) return "client-rect";
    // UIA returns physical pixels. Ratios keep the probe in the same DPI
    // coordinate system as GetWindowRect and ScreenToClient.
    Point point = new Point();
    point.X = outer.Left + (int)((outer.Right - outer.Left) * x);
    point.Y = outer.Top + (int)((outer.Bottom - outer.Top) * y);
    Point local = point;
    if (!ScreenToClient(hwnd, ref local)) return "mapping";
    if (local.X < 0 || local.Y < 0 || local.X >= client.Right || local.Y >= client.Bottom)
        return "outside";
    if (WindowFromPoint(point) != hwnd) return "covered";
    if (!Active(hwnd, pid)) return "foreground";
    // DirectComposition windows may have no GDI redirection bitmap.
    // Read exactly one composited point, bound to the same client throughout.
    IntPtr dc = GetDC(IntPtr.Zero);
    if (dc == IntPtr.Zero) return "no-dc";
    uint value;
    try {
        string reason = CheckPoint(hwnd, pid, outer, client, point, local);
        if (reason != null) return reason;
        value = GetPixel(dc, point.X, point.Y);
        reason = CheckPoint(hwnd, pid, outer, client, point, local);
        if (reason != null) return reason;
        if (value == 0xffffffff) return "no-pixel";
    } finally {
        ReleaseDC(IntPtr.Zero, dc);
    }
    uint r = value & 255, g = (value >> 8) & 255, b = (value >> 16) & 255;
    if (r >= 200 && g <= 55 && b <= 55) return "R";
    if (r <= 55 && g >= 200 && b <= 55) return "G";
    if (r <= 55 && g <= 55 && b >= 200) return "B";
    if (r >= 200 && g <= 55 && b >= 200) return "M";
    return "?";
}
"""


ANIMATION = r"""
    $nonce = $env:IRIS_UIA_ANIMATION
    if ($nonce -cnotmatch '^[0-9a-f]{8}$') { throw 'wrong fixture identity' }
    $gif = 'motion-' + $nonce + '.gif'
    $png = 'still-' + $nonce + '.png'

    function Get-Picture($label) {
        Test-IrisStatus 'input-status' $label
        if ((Find-IrisNode 'input-play') -or (Find-IrisNode 'transport') -or
            (Find-IrisNode 'position')) { throw 'wrong content' }
        $image = Wait-Iris 'photo-image' { Find-IrisNode 'photo-image' }
        Assert-IrisOwner $image
        if ($image.Current.ControlType -ne $types::Image -or
            $image.Current.Name -cne '图片，192 × 128 像素' -or $image.Current.IsOffscreen) {
            throw 'wrong picture'
        }
        Write-IrisNode $image 'observed'
        return $image
    }

    function Read-Picture($image, $label) {
        Assert-IrisOwner $image
        Assert-IrisOwner $script:focused
        $button = $script:focused.Current
        if (!$button.HasKeyboardFocus -or !$button.IsEnabled -or
            $button.ControlType -ne $types::Button -or $button.Name -cne $label) {
            throw 'control changed'
        }
        if ($label -ceq '放大') {
            if ($button.AutomationId -cne 'photo-in' -or (Find-IrisNode 'photo-animation')) {
                throw 'animation still present'
            }
        } elseif ($button.AutomationId -cne 'photo-animation') {
            throw 'wrong animation control'
        }
        $outer = $window.Current.BoundingRectangle
        $area = $image.Current.BoundingRectangle
        if ($area.Width -lt 16 -or $area.Height -lt 16 -or $outer.Width -le 0 -or $outer.Height -le 0) {
            throw 'empty image bounds'
        }
        $x = ($area.Left + $area.Width / 2 - $outer.Left) / $outer.Width
        $y = ($area.Top + $area.Height / 2 - $outer.Top) / $outer.Height
        $result = [IrisProbe.Window]::PictureColor($handle, $player.Id, $x, $y)
        if ($result -cnotin 'R', 'G', 'B', 'M', '?') {
            $script:stage = $script:stage + '-' + $result
            throw 'unavailable picture sample'
        }
        return $result
    }

    function Watch-Picture($phase, $image, $label, $duration) {
        $script:stage = $phase
        # Allow the compositor to present the just-confirmed change.
        $null = Wait-Iris $phase {
            $color = Read-Picture $image $label
            if ($phase -ceq 'still') { $color -ceq 'M' } else { $color -cin 'R','G','B' }
        }
        $clock = [Diagnostics.Stopwatch]::StartNew()
        do {
            $sample = Read-Picture $image $label
            $ms = $clock.ElapsedMilliseconds
            [Console]::WriteLine(('{0} sample {1} {2} {3}' -f $player.Id, $phase, $ms, $sample))
            if ($ms -ge $duration) { break }
            Start-Sleep -Milliseconds 70
        } while ($true)
        [Console]::WriteLine(('{0} end {1}' -f $player.Id, $phase))
    }

    $image = Get-Picture ('1/3  已选媒体  ' + $gif)
    $pause = Get-IrisFocus 'photo-animation' '暂停动图' $true
    Watch-Picture 'playing' $image '暂停动图' 3400
    Assert-IrisOwner $pause
    if (!$pause.Current.HasKeyboardFocus) { throw 'lost focus' }
    Invoke-IrisButton $pause
    $play = Get-IrisFocus 'photo-animation' '播放动图' $false
    Watch-Picture 'paused' $image '播放动图' 2500
    Send-IrisKey 13
    $pause = Get-IrisFocus 'photo-animation' '暂停动图' $false
    Watch-Picture 'resumed' $image '暂停动图' 3400
    Assert-IrisOwner $pause
    $oldAction = $pause.GetCurrentPattern($invoke)
    $oldImage = $image
    Send-IrisKey 34
    $image = Get-Picture ('2/3  已选媒体  ' + $png)
    if (Find-IrisNode 'photo-animation') { throw 'old animation still exposed' }
    Test-IrisRetired 'animation' { $oldAction.Invoke() }
    Test-IrisRetired 'picture' { $null = $oldImage.GetCurrentPropertyValue($element::NameProperty) }
    $zoom = Get-IrisFocus 'photo-in' '放大' $true
    Watch-Picture 'still' $image '放大' 2500
    Send-IrisKey 34
    $image = Get-Picture ('3/3  已选媒体  ' + $gif)
    $pause = Get-IrisFocus 'photo-animation' '暂停动图' $true
    Test-IrisRetired 'reopened' { $oldAction.Invoke() }
    Watch-Picture 'reopened' $image '暂停动图' 3400
"""


def helper():
    source = profile.helper()
    start = "\n    function Test-IrisVideo() {"
    marker = "\n'@\n\n    function Wait-Iris"
    first = "if (!$script:foreground -and $id -ne 'transport')"
    if not profile.PROFILE or any(source.count(anchor) != 1 for anchor in (profile.PROFILE, marker, first, start)):
        raise RuntimeError("unrecognized Windows UIA helper")
    prefix, _, scenario = source.partition(start)
    if profile.PROFILE not in scenario:
        raise RuntimeError("unrecognized Windows UIA scenario")
    prefix = prefix.replace(marker, PIXEL + marker)
    prefix = prefix.replace(first, "if (!$script:foreground -and $id -ne 'photo-animation')")
    return prefix + ANIMATION + scenario.partition(profile.PROFILE)[2]


def _watch(lines, pid, phase):
    # Independently judge the sampled colors, cadence and coverage in
    # Python. Neither a button label nor a helper's "success" suffices.
    moving = phase in ("playing", "resumed", "reopened")
    span = 3400 if moving else 2500
    gap = 300
    samples = []
    for row in lines:
        if row == f"{pid} end {phase}":
            break
        found = re.fullmatch(rf"{pid} sample {phase} ([0-9]{{1,4}}) ([RGBM])", row)
        if not found:
            raise RuntimeError(f"unexpected {phase} sample")
        ms, color = int(found[1]), found[2]
        if (not samples and ms > gap) or (samples and not 0 < ms - samples[-1][0] <= gap):
            raise RuntimeError(f"poor {phase} sampling coverage")
        samples.append((ms, color))
    else:
        raise RuntimeError(f"missing {phase} observations")
    if not samples or not span <= samples[-1][0] <= span + gap:
        raise RuntimeError(f"incomplete {phase} observations")
    if not moving:
        colors = {color for _, color in samples}
        if (phase == "still" and colors != {"M"}) or (phase == "paused" and (len(colors) != 1 or "M" in colors)):
            raise RuntimeError(f"picture changed while {phase}")
        return

    holds = dict(zip("RGB", fixtures.HOLDS, strict=True))
    order = {"R": "G", "G": "B", "B": "R"}
    changes = 0
    since, previous = samples[0]
    for ms, color in samples:
        if color not in order:
            raise RuntimeError(f"unexpected {phase} color")
        if color == previous:
            if ms - since > holds[previous] + gap:
                raise RuntimeError(f"stalled {phase} frame")
            continue
        if order[previous] != color or (changes and abs(ms - since - holds[previous]) > gap):
            raise RuntimeError(f"unexpected {phase} order or timing")
        changes += 1
        since, previous = ms, color
    if changes < 4:
        raise RuntimeError(f"missing {phase} loop")


def validate(pid, nonce, output):
    if type(pid) is not int or pid <= 0 or not re.fullmatch("[0-9a-f]{8}", nonce):
        raise RuntimeError("invalid animation observation identity")
    lines = iter(output.splitlines())

    def expect(row):
        if next(lines, None) != f"{pid} {row}":
            raise RuntimeError("unexpected animation observation")

    def picture(slot, name):
        expect(f"input-status ControlType.StatusBar {slot}/3  已选媒体  {name} observed")
        expect("photo-image ControlType.Image 图片，192 × 128 像素 observed")

    motion = f"motion-{nonce}.gif"
    pause = "photo-animation ControlType.Button 暂停动图 focus=True"
    picture(1, motion)
    expect(pause)
    _watch(lines, pid, "playing")
    expect("photo-animation ControlType.Button 播放动图 focus=True")
    _watch(lines, pid, "paused")
    expect(pause)
    _watch(lines, pid, "resumed")
    picture(2, f"still-{nonce}.png")
    expect("retired animation rejected")
    expect("retired picture rejected")
    expect("photo-in ControlType.Button 放大 focus=True")
    _watch(lines, pid, "still")
    picture(3, motion)
    expect(pause)
    expect("retired reopened rejected")
    _watch(lines, pid, "reopened")
    expect("nodes removed")
    if next(lines, None) is not None:
        raise RuntimeError("extra animation observations")


def run(binary: Path):
    if sys.platform != "win32":
        raise RuntimeError("animation UIA requires an idle visible Windows desktop")
    binary = binary.resolve(strict=True)
    script = helper()
    with tempfile.TemporaryDirectory(prefix="iris-animation-uia-") as temp:
        root = Path(temp).resolve()
        env = profile.base.environment("windows", root, os.environ)
        if not env.get("SYSTEMROOT"):
            raise RuntimeError("Windows system directory unavailable")
        shell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        nonce = secrets.token_hex(4)
        inputs = make_inputs(root, nonce)
        before = profile._snapshot(root / "media")
        player = subprocess.Popen([binary, "--", *inputs], cwd=root, env=env, stdin=subprocess.DEVNULL,
                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            output = profile._command(
                [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", script], root,
                dict(env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_M2="1", IRIS_UIA_ANIMATION=nonce), 90,
            )
            if player.wait(timeout=3):
                raise RuntimeError("animation player did not exit normally")
            validate(player.pid, nonce, output)
            if any(root.glob("iris-next-dev-*")):
                raise RuntimeError("temporary player profile still present")
            if profile._snapshot(root / "media") != before:
                raise RuntimeError("animation inputs changed")
        except subprocess.TimeoutExpired:
            raise RuntimeError("animation player timed out") from None
        finally:
            if player.poll() is None:
                player.kill()
                player.wait(timeout=5)
    print("Verified Windows animation UIA controls, RGB motion, pause, resume, static switch and retired nodes")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, type=Path, help="ordinary Iris Next executable")
    try:
        run(parser.parse_args().bin)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Animation UIA launch or cleanup failed ({type(error).__name__})")
