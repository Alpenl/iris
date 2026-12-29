"""M1-2c. Ordinary Iris on an idle visible Windows desktop, synthetic media only.

One profile owner plays continuously. Forward three large pictures in turn.
Use --rounds 6, 7 or 8 for the same album with three recovery samples per close.
Use UIA for actions and playback clocks, guarded one-point composited color
reads for zoom and recovery. Report process observations, never a sign-off.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import tempfile
import time
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
try:
    import probe_animation_uia as animation
    import probe_photo_window as photo
    import probe_workspace_uia as workspace
    from probe_workspace_uia import forward, profile
finally:
    del sys.path[0]


ROUNDS = (3, 6, 7, 8)


def duration(count):
    if type(count) is not int or count not in ROUNDS:
        raise RuntimeError("invalid pressure round count")
    return 90 if count == 3 else 180


def make_inputs(root, count=3):
    folder = root / "media"
    folder.mkdir()
    clip = folder / "probe.y4m"
    forward.restart.write_clip(clip)
    # Extend only the long trial. The same two Y4M plates alternate every
    # second, leaving enough playback for three idle intervals after each close.
    with clip.open("r+b") as stream:
        header = stream.readline()
        data = stream.read()
        if len(data) != 9222 * 100 or b" F10:1 " not in header:
            raise RuntimeError("unexpected video fixture")
        stream.seek(len(header))
        for _ in range(duration(count) // 2):
            stream.write(data[:92220])
            stream.write(data[-92220:])
    images = []
    for pair in ("RG", "GB", "BR"):
        # A fixed point 96 pixels right of center maps to +96 source pixels
        # at actual size and +48 at 200%. The color boundary lies at +72.
        outer, inner = (bytes(photo.RGB[key]) for key in pair)
        row = b"\0" + outer * (2048 - 72) + inner * 144 + outer * (2048 - 72)
        encoder = zlib.compressobj(1)
        content = b"".join(encoder.compress(row) for _ in range(3072)) + encoder.flush()
        path = folder / (pair + ".png")
        with path.open("xb") as stream:
            stream.write(b"\x89PNG\r\n\x1a\n")
            stream.write(photo._chunk(b"IHDR", struct.pack(">2I5B", 4096, 3072, 8, 2, 0, 0, 0)))
            stream.write(photo._chunk(b"IDAT", content))
            stream.write(photo._chunk(b"IEND", b""))
        images.append(path)
    return clip, images


def helper():
    # A forwarded peer need not be MainWindowHandle. Preserve per-thread
    # enumeration, PID checks, single-point occlusion guards and timeouts.
    section = workspace.section
    base = profile.base.UIA
    prefix = section(forward.UIA, end="\n    if ($close -ne [IntPtr]::Zero) {")
    marker = "\n'@\n    $player ="
    if prefix.count(marker) != 1:
        raise RuntimeError("unrecognized window helper")
    active = section(base, "public static bool Active(", "public static bool PostKey(")
    probes = r"""
[DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
public static bool Gone(IntPtr hwnd) {
    int owner;
    return hwnd != IntPtr.Zero && GetWindowThreadProcessId(hwnd, out owner) == 0;
}
public static string Unknown = "other";
private static string Contrast = "other";
""" + active
    # Diagnose only the shared reader's unknown branch. The single guarded
    # pixel, thresholds and classification returned to the test are unchanged.
    unknown = '    return "?";'
    if animation.PIXEL.count(unknown) != 1:
        raise RuntimeError("unrecognized pixel helper")
    probes += animation.PIXEL.replace(unknown, r"""
    Unknown = (r == 0 && g == 0 && b == 0) ? "black"
        : (r <= 24 && g <= 24 && b <= 24) ? "dark"
        : (r > 55 && g <= 55 && b > 55) ? "mix"
        : (Math.Max(r, Math.Max(g, b)) - Math.Min(r, Math.Min(g, b)) <= 12) ? "gray"
        : "other";
    Contrast = (r > 55 && g > 55 && b <= 55) ? "rg"
        : (g > 55 && b > 55 && r <= 55) ? "gb" : Unknown;
""" + unknown) + r"""
// Diagnostic only. The center has already failed. Visit three distinct
// nearby positions once each. Only return coarse classes and time offsets.
public static string FailurePoints(IntPtr hwnd, System.Diagnostics.Process process,
                                   System.Diagnostics.Stopwatch idle, long failedAt) {
    int pid = process.Id;
    Rect outer, client;
    if (process.HasExited || !Ready(hwnd, pid) || !Active(hwnd, pid) ||
        !GetWindowRect(hwnd, out outer) || !GetClientRect(hwnd, out client) ||
        client.Right < 512 || client.Bottom < 256) return "blocked";
    string[] result = new string[3];
    for (int i = 0; i < 3; i++) {
        Rect frame, area;
        if (idle.ElapsedMilliseconds - failedAt > 250) return "late";
        if (process.HasExited || !Ready(hwnd, pid) || !Active(hwnd, pid) ||
            !GetWindowRect(hwnd, out frame) || !frame.Equals(outer) ||
            !GetClientRect(hwnd, out area) || !area.Equals(client)) return "blocked";
        // Flank the old vertical stripe and sample just below center between
        // the flanks. Each call repeats the shared pre/post occlusion checks.
        double x = i == 0 ? 0.35 : (i == 1 ? 0.50 : 0.65);
        string code = PictureColor(hwnd, pid, x, i == 1 ? 0.54 : 0.50);
        long ms = idle.ElapsedMilliseconds - failedAt;
        if (process.HasExited || !Ready(hwnd, pid) || !Active(hwnd, pid) ||
            !GetWindowRect(hwnd, out frame) || !frame.Equals(outer) ||
            !GetClientRect(hwnd, out area) || !area.Equals(client)) return "blocked";
        if (ms < 0 || ms > 250) return "late";
        if (code == "?") code = Contrast;
        else if (code == "R" || code == "G" || code == "B" || code == "M")
            code = code.ToLowerInvariant();
        else return "blocked";
        result[i] = code + " " + ms.ToString(System.Globalization.CultureInfo.InvariantCulture);
    }
    return String.Join(" ", result);
}
"""
    prefix = prefix.replace(marker, probes + marker)
    wait = section(base, "\n    function Wait-Iris(", "\n    $handle = Wait-Iris 'window'")
    return prefix + wait + PRESSURE + workspace.ERRORS


PRESSURE = r"""
    $live = [IntPtr]::new([long]$env:IRIS_UIA_LIVE)
    $round = [int]$env:IRIS_UIA_ROUND
    $peer = [IntPtr]::Zero
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $stage = 'owner'
    $limit = [int]$env:IRIS_UIA_ROUNDS
    if ($limit -notin 3,6,7,8 -or $round -lt 0 -or $round -gt $limit -or
        ![IrisForward.Frame]::Ready($live, $player.Id)) { throw 'wrong owner' }
    $duration = if ($limit -eq 3) { 90 } else { 180 }
    $idleCount = if ($limit -eq 3) { 1 } else { 3 }
    # workspace.ERRORS accepts a fixed, redacted phase prefix. A generic
    # point failure alone loses the call site when the helper is unwound.
    $script:editPhase = 'r' + $round

    function Read-Playback {
        $sample = Read-Frame $live
        if (!$sample -or $sample.Mode -cne 'normal' -or $sample.Total -ne $duration) { throw 'wrong playback' }
        return $sample
    }

    function Write-Sample($step, $scale, $color, $latency) {
        $script:stage = 'clock'
        $sample = Read-Playback
        $script:windowClock = [long][math]::Round($sample.Value * 1000)
        $script:stage = 'resources'
        $player.Refresh()
        if ($player.HasExited) { throw 'player exited' }
        [Console]::WriteLine(([string]::Format([cultureinfo]::InvariantCulture,
            '{0} {1} {2} {3} {4} {5} {6:F3}/{7:F3} {8} {9} {10} {11} {12} {13} {14}',
            $sample.Pid, $sample.Frame, $peer.ToInt64(), $round, $step, $watch.ElapsedMilliseconds,
            $sample.Value, $sample.Total, $scale, $color, $latency, $player.Threads.Count,
            $player.HandleCount, $player.WorkingSet64, $player.PrivateMemorySize64)))
    }

    function Assert-Photo($node) {
        Assert-Owner $peer $window
        Assert-Owner $peer $node
        if (![IrisForward.Frame]::Active($peer, $player.Id)) { throw 'foreground changed' }
    }

    function Read-Point($frame, $x, $y, $phase) {
        $priorPhase = $script:editPhase
        $priorStage = $script:stage
        $script:editPhase = 'r' + $round + '-' + $phase
        $script:stage = 'point-entry'
        if ($player.HasExited) { throw 'player exited' }
        if (($frame -ne $live -and $frame -ne $peer) -or
            ![IrisForward.Frame]::Ready($frame, $player.Id)) { throw 'wrong owner' }
        if (![IrisForward.Frame]::Active($frame, $player.Id)) { throw 'foreground changed' }
        $value = [IrisForward.Frame]::PictureColor($frame, $player.Id, $x, $y)
        if ($value -cnotin 'R','G','B','?') {
            $script:stage = 'point-' + $value
            throw 'point unavailable'
        }
        $script:stage = $priorStage
        $script:editPhase = $priorPhase
        return $value
    }

    function Read-ZoomColor($wanted, $phase) {
        return Wait-Iris 'zoom-color' {
            Assert-Photo $image
            $outer = $window.Current.BoundingRectangle
            $area = $image.Current.BoundingRectangle
            if ($area.Width -lt 220 -or $area.Height -lt 16 -or $outer.Width -le 0 -or
                $outer.Height -le 0 -or $image.Current.IsOffscreen) { throw 'empty image' }
            $x = ($area.Left + $area.Width / 2 + 96 - $outer.Left) / $outer.Width
            $y = ($area.Top + $area.Height / 2 - $outer.Top) / $outer.Height
            $color = Read-Point $peer $x $y $phase
            if ($color -ceq $wanted) { return $color }
        }
    }

    function Set-Zoom($id, $label, $percent, $step) {
        $script:editPhase = 'r' + $round + '-zoom-' + $step
        $script:stage = $id
        $button = Get-Node $peer $window $id
        if (!$button -or $id -cnotin 'photo-actual','photo-in','photo-out' -or
            $button.Current.ControlType -ne $types::Button -or $button.Current.Name -cne $label -or
            !$button.Current.IsKeyboardFocusable -or !$button.Current.IsEnabled -or
            $button.Current.IsOffscreen) { throw 'wrong control' }
        if ($step -eq 0) {
            Assert-Owner $peer $button
            if (![IrisForward.Frame]::Active($live, $player.Id) -and
                ![IrisForward.Frame]::Active($peer, $player.Id)) { throw 'foreground changed' }
        } else { Assert-Photo $button }
        if (!$button.Current.HasKeyboardFocus) { $button.SetFocus() }
        $initial = $step -eq 0
        $null = Wait-Iris ($id + '-focus') {
            Assert-Owner $peer $button
            if (!$initial) { Assert-Photo $button }
            $button.Current.HasKeyboardFocus -and [IrisForward.Frame]::Active($peer, $player.Id)
        }
        Assert-Photo $button
        $action = if ($step -eq 0) {
            $button.GetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern)
        } else { $button.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern) }
        if (!$button.Current.HasKeyboardFocus -or !$button.Equals((Get-Node $peer $window $id))) {
            throw 'target no longer focused'
        }
        $elapsed = [Diagnostics.Stopwatch]::StartNew()
        Assert-Photo $button
        if ($step -eq 0) { $action.Toggle() } else { $action.Invoke() }
        $status = Wait-Iris ($id + '-scale') {
            Assert-Photo $image
            $item = Get-Node $peer $window 'photo-scale'
            if ($item -and $item.Current.ControlType -eq $types::StatusBar -and
                $item.Current.Name -ceq ('缩放比例 ' + $percent + '%')) { return $item }
        }
        $latency = $elapsed.ElapsedMilliseconds
        $value = $status.Current.Name
        if ($value -cnotmatch '^缩放比例 ([0-9]+)%$') { throw 'wrong scale' }
        $observed = [int]$Matches[1]
        $color = '-'
        $phase = 'zoom-' + $step + '-p' + $observed
        if ($observed -eq 100) { $color = Read-ZoomColor $outside $phase }
        if ($observed -eq 200) { $color = Read-ZoomColor $inside $phase }
        if ($step -ne 0) { Start-Sleep -Milliseconds 155 }
        Assert-Photo $image
        Write-Sample $step $observed $color $latency
        $script:editPhase = 'r' + $round
    }

    $null = Read-Playback
    $frames = @(Get-Frames)
    if ($round -eq 0) {
        if ($frames.Count -ne 1 -or $live -notin $frames) { throw 'wrong owner' }
        $owner = $element::FromHandle($live)
        $button = Get-Node $live $owner 'transport'
        Assert-Owner $live $button
        $button.SetFocus()
        $null = Wait-Iris 'primary-focus' {
            $button.Current.HasKeyboardFocus -and [IrisForward.Frame]::Active($live, $player.Id)
        }
        $step = 0
    } else {
        $peer = Wait-Iris 'peer' {
            $frames = @(Get-Frames)
            if ($frames.Count -gt 2 -or $live -notin $frames) { throw 'wrong owner' }
            if ($frames.Count -eq 2) { $frames | Where-Object { $_ -ne $live } }
        }
        if ($peer -eq $live -or ![IrisForward.Frame]::Ready($peer, $player.Id)) { throw 'wrong owner' }
        $window = $element::FromHandle($peer)
        $image = Wait-Iris 'large-image' {
            $photo = Get-Node $peer $window 'photo-image'
            if ($photo -and $photo.Current.Name -ceq '图片，4096 × 3072 像素') { return $photo }
        }
        if ($image.Current.ControlType -ne $types::Image -or (Get-Node $peer $window 'transport') -or
            (Get-Node $peer $window 'launch-mode')) { throw 'wrong picture' }
        $slot = ($round - 1) % 3
        $outside = @('R','G','B')[$slot]
        $inside = @('G','B','R')[$slot]
        $step = 0
        Set-Zoom 'photo-actual' '切换实际大小' 100 $step
        foreach ($cycle in 1,2) {
            foreach ($scale in 119,141,168,200) { $step++; Set-Zoom 'photo-in' '放大' $scale $step }
            foreach ($scale in 168,141,119,100) { $step++; Set-Zoom 'photo-out' '缩小' $scale $step }
        }
        $stage = 'peer-close'
        $frames = @(Get-Frames)
        if ($frames.Count -ne 2 -or $peer -notin $frames -or $live -notin $frames) { throw 'wrong owner' }
        Assert-Photo $image
        $pattern = $window.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern)
        Assert-Photo $image
        $pattern.Close()
        $null = Wait-Iris 'peer-release' {
            $frames = @(Get-Frames)
            $frames.Count -eq 1 -and $live -in $frames -and [IrisForward.Frame]::Gone($peer)
        }
        $step++
    }

    $videoPhase = if ($round -eq 0) { 'base' } else { 'recover' }
    $script:editPhase = 'r' + $round + '-' + $videoPhase
    $readyColor = Wait-Iris 'visible-video' {
        if ([IrisForward.Frame]::Active($live, $player.Id)) {
            $observedReady = Read-Point $live 0.5 0.5 ($videoPhase + '-ready')
            # A closed photo can still be composited over the live HWND.
            # At 100% its stripe may itself be red or blue. Require the two
            # flanks and the center to agree on a solid video frame.
            if ($observedReady -cin 'R','B') {
                $left = Read-Point $live 0.35 0.5 ($videoPhase + '-ready-left')
                $right = Read-Point $live 0.65 0.5 ($videoPhase + '-ready-right')
                if ($left -ceq $observedReady -and $right -ceq $observedReady) {
                    return $observedReady
                }
            }
        }
    }
    Write-Sample $step 0 '-' 0
    $sourcePhase = $videoPhase
    foreach ($pass in 1..$idleCount) {
        $videoPhase = $sourcePhase + '-i' + $pass
        $script:editPhase = 'r' + $round + '-' + $videoPhase
        $stage = 'video-recovery'
        $index = 0
        $lastTick = 0
        $colors = ''
        $idle = [Diagnostics.Stopwatch]::StartNew()
        do {
            $point = Read-Point $live 0.5 0.5 ($videoPhase + '-s' + $index)
            $tick = $idle.ElapsedMilliseconds
            if ($point -cnotin 'R','B') {
                # This exact point already failed. Never resample it, wait for
                # another color or turn a moving clock into a passing frame.
                $kind = if ($point -ceq 'G') { 'green' } else { [IrisForward.Frame]::Unknown }
                $gap = if ($index -eq 0) { 'na' } else { $tick - $lastTick }
                $after = 'na'
                try {
                    if (!$player.HasExited -and [IrisForward.Frame]::Active($live, $player.Id)) {
                        $current = Read-Playback
                        $after = [long][math]::Round($current.Value * 1000)
                    }
                } catch { $after = 'na' }
                # Only after the original point failed, with the photo HWND
                # gone and the same playing primary still owned and active.
                if ($round -gt 0 -and $after -is [long]) {
                    $detail = 'blocked'
                    try {
                        if (!$player.HasExited -and [IrisForward.Frame]::Gone($peer) -and
                            [IrisForward.Frame]::Active($live, $player.Id)) {
                            $detail = [IrisForward.Frame]::FailurePoints($live, $player, $idle, $tick)
                        }
                        [Console]::WriteLine(('contrast {0} {1} {2} {3} {4} {5} {6}' -f
                            $player.Id, $live.ToInt64(), $round, $pass, $index, $readyColor, $detail))
                    } catch { } # A diagnostic error must not replace the failed sample.
                }
                $script:editPhase = 'r' + $round + '-' + $videoPhase + '-s' + $index
                $script:stage = $kind + '-t' + $tick + '-g' + $gap + '-v' + $script:windowClock + '-' + $after
                throw 'invalid video color'
            }
            $lastTick = $tick
            if (!$colors.EndsWith($point)) { $colors += $point }
            $index++
            Start-Sleep -Milliseconds 80
        } while ($idle.ElapsedMilliseconds -lt 1600)
        $frames = @(Get-Frames)
        if ($frames.Count -ne 1 -or $live -notin $frames -or
            ![IrisForward.Frame]::Active($live, $player.Id)) { throw 'wrong owner' }
        $step++
        Write-Sample $step 0 $colors 0
    }
"""

RESOURCES = ("threads", "handles", "working_set_bytes", "private_bytes")
ROW = re.compile(r"([1-9]\d{0,9}) ([1-9]\d{0,18}) (\d{1,19}) ([0-8]) (\d{1,2}) (\d{1,6}) "
                 r"(\d{1,3}\.\d{3}/(?:90|180)\.000) (\d{1,3}) ([-RGB]{1,8}) (\d{1,5})"
                 + r" ([1-9]\d{0,18})" * 4, re.ASCII)


def phase(number, step, rest):
    if step < rest:
        return f"r{number}-zoom-{step}"
    source = "recover" if number else "base"
    return f"r{number}-{source}-i{step - rest}"


def timing(elapsed, delta):
    return f"elapsed_ms={elapsed} clock_delta_ms={round(1000 * delta)}"


def validate(pid, live, number, previous, output, count=3, samples=None):
    total = duration(count)
    idle_count = 1 if count == 3 else 3
    scales = [100] + [119, 141, 168, 200, 168, 141, 119, 100] * 2 if number else []
    lines = output.splitlines()
    rest = len(scales)
    if number not in range(count + 1):
        raise RuntimeError("invalid pressure round")
    expected = scales + [0] * (idle_count + 1)
    peer = None
    observations, timestamps, clocks, latencies, colors = [], [], [], [], []
    recovery = []
    # Preserve only the independently checked prefix on failure. A partial
    # transcript can never produce a completed round.
    for i, line in enumerate(lines):
        if i >= len(expected):
            raise RuntimeError("extra pressure observations")
        scale = expected[i]
        row = ROW.fullmatch(line)
        if not row:
            raise RuntimeError("malformed pressure observations")
        owner, primary, other, epoch, step, ms = map(int, row.groups()[:6])
        position, length = row[7].split("/")
        clock, percent, color, latency = float(position), int(row[8]), row[9], int(row[10])
        if peer is None:
            peer = other
        if ((owner, primary, other, epoch, step) != (pid, live, peer, number, i)
                or peer == live or bool(peer) != bool(number)):
            raise RuntimeError("replaced pressure owner or peer")
        if (float(length) != total or not 0 <= clock < total or clock + 0.05 < previous
                or (i and ms <= timestamps[-1])
                or (i and clock - previous > (ms - timestamps[-1]) / 1000 + 1.2)):
            raise RuntimeError(f"{phase(number, i, rest)} invalid clock at {ms} ms")
        if (percent != scale or latency > 6000 or (not scale and latency)
                or (i and latency > ms - timestamps[-1])):
            raise RuntimeError("unexpected zoom or response interval")
        if i > rest:
            if not re.fullmatch(r"(?:RB|BR)(?:R|B)*", color) or any(a == b for a, b in zip(color, color[1:])):
                detail = timing(ms - timestamps[-1], clock - previous)
                raise RuntimeError(f"{phase(number, i, rest)} color-transition {detail}")
            recovery.append(color)
        elif scale in (100, 200):
            if color != ("RGB" if scale == 100 else "GBR")[(number - 1) % 3]:
                raise RuntimeError("incorrect composed zoom")
            colors.append(color)
        elif color != "-":
            raise RuntimeError("unexpected color sample")
        # Check each interval as it finishes, before retaining its last row.
        if (number and i in (8, 16)) or i > rest:
            start = i - 8 if i < rest else i - 1
            elapsed = ms - timestamps[start]
            advance = clock - clocks[start]
            if not 1200 <= elapsed <= 6000 or (i > rest and elapsed < 1600):
                raise RuntimeError(f"{phase(number, i, rest)} interval {timing(elapsed, advance)}")
            if not 0.4 <= advance <= elapsed / 1000 + 1.2:
                raise RuntimeError(f"{phase(number, i, rest)} clock {timing(elapsed, advance)}")
        observations.append(dict(zip(RESOURCES, map(int, row.groups()[10:]), strict=True)))
        if samples is not None:
            samples.append(dict(observations[-1], step=i, sample_ms=ms, clock_s=clock, scale_percent=percent,
                                colors=color, ack_ms=latency))
        timestamps.append(ms)
        clocks.append(clock)
        latencies.append(latency)
        previous = clock
    if len(lines) != len(expected):
        raise RuntimeError("incomplete pressure observations")
    result = dict(sample_ms=timestamps, clock_s=clocks, recovery_colors=recovery[0],
                  before_idle=observations[rest], idle=observations[rest + 1])
    if idle_count > 1:
        result["idle_samples"] = [
            dict(observations[i], elapsed_ms=timestamps[i] - timestamps[rest], clock_s=clocks[i],
                 recovery_colors=sequence)
            for i, sequence in enumerate(recovery, rest + 1)
        ]
    if number:
        result.update(zoom_colors="".join(colors), zoom_ack_ms=latencies[1:17],
                      observed_peak={k: max(item[k] for item in observations[:rest]) for k in RESOURCES})
    return result


UIA_FAILURE = re.compile(r"UIA [a-z][a-z0-9_-]{0,63} line [0-9]+ [a-zA-Z]+")


class PressureFailed(RuntimeError):
    def __init__(self, detail, raw):
        super().__init__(detail)
        # Write-Sample ends every row with a newline. A timeout can cut a
        # numeric field short and still leave a syntactically plausible row.
        self.raw = raw if raw.endswith("\n") else raw.rpartition("\n")[0]


def pressure_command(command, root, env, timeout):
    # Same watchdog and redaction as profile._command, but keep stdout for
    # strict validation of the already completed samples on a failed exit.
    try:
        result = subprocess.run(
            command, cwd=root, env=env, stdin=subprocess.DEVNULL, capture_output=True,
            creationflags=subprocess.CREATE_NO_WINDOW, encoding="utf-8", errors="replace", timeout=timeout,
        )
    except subprocess.TimeoutExpired as exc:
        raw = exc.stdout or b""
        if isinstance(raw, bytes):
            raw = raw.decode("utf-8", errors="replace")
        raise PressureFailed("pressure probe timed out", raw) from None
    if result.returncode or result.stderr:
        detail = result.stderr.strip()
        if not UIA_FAILURE.fullmatch(detail):
            detail = f"pressure helper failed (exit {result.returncode})"
        raise PressureFailed(detail, result.stdout)
    return result.stdout


def failure_points(error, pid, live, number, samples):
    """Bind the optional diagnostic to this process, failed interval and last verified clock."""
    match = re.fullmatch(
        rf"UIA r{number}-recover-i([1-3])-s([0-9]{{1,2}})-(green|black|dark|mix|gray|other)"
        r"-t[0-9]+-g(?:na|[0-9]+)-v([0-9]+)-[0-9]+-failed line [0-9]+ RuntimeException",
        str(error), re.ASCII,
    )
    lines = error.raw.splitlines()
    if not number or not match or len(lines) != len(samples) + 1:
        return
    interval, index, failed, clock = match.groups()
    if len(samples) != 17 + int(interval) or abs(round(samples[-1]["clock_s"] * 1000) - int(clock)) > 1:
        return
    prefix = f"contrast {pid} {live} {number} {interval} {index} "
    if not lines[-1].startswith(prefix):
        return
    ready, _, detail = lines[-1][len(prefix):].partition(" ")
    if ready not in ("R", "B"):
        return
    result = dict(ready=ready, failed=failed, interval=int(interval), sample=int(index))
    if detail in ("blocked", "late"):
        return dict(result, status=detail)
    tokens = detail.split(" ")
    if len(tokens) != 6:
        return
    last = 0
    for key, label, elapsed in zip(("left", "below", "right"), tokens[::2], tokens[1::2], strict=True):
        if (label not in {"r", "g", "b", "m", "black", "dark", "mix", "gray", "other", "rg", "gb"}
                or not re.fullmatch("[0-9]{1,3}", elapsed) or not last <= int(elapsed) <= 250):
            return
        last = int(elapsed)
        result[key] = {"class": label, "elapsed_ms": last}
    return dict(result, status="observed")


class Trial(forward.Trial):
    def video(self, player, total, previous=None):
        if total == 90:
            return self.observe(player, (90,), previous)[90]
        # The ordinary driver's fixed fixture list does not include the
        # extended clip. Keep the original HWND, role, source and clock checks.
        lines = self._uia(player, 1).splitlines()
        if len(lines) != 2 or player.poll() is not None:
            raise RuntimeError("missing long video window")
        first = None
        for step, line in enumerate(lines):
            row = forward._ROW.fullmatch(line)
            if (not row or int(row[1]) != player.pid or row[3] != "normal" or int(row[4]) != step
                    or float(row[7]) != total or not 0 <= float(row[6]) < total):
                raise RuntimeError("wrong long video owner or source")
            hwnd, ms, clock = int(row[2]), int(row[5]), float(row[6])
            if not step:
                if previous and (hwnd != previous[total][0] or clock + 0.05 < previous[total][1]):
                    raise RuntimeError("long video replaced or rewound")
                first = hwnd, ms, clock
            else:
                elapsed = ms - first[1]
                if (hwnd != first[0] or not 1200 <= elapsed <= 6000 or
                        not 0.4 <= clock - first[2] <= elapsed / 1000 + 1.2):
                    raise RuntimeError("long video stalled")
        return hwnd, clock

    def pressure(self, player, live, number, previous, count, forward_ms=None):
        if player.poll() is not None:
            raise RuntimeError("pressure owner exited early")
        shell = Path(self.env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        env = dict(self.env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_LIVE=str(live),
                   IRIS_UIA_COUNT="2" if number else "1", IRIS_UIA_CLOSE="0", IRIS_UIA_ROUND=str(number),
                   IRIS_UIA_ROUNDS=str(count))
        samples = []
        self.history["partial_round"] = dict(number=number, samples=samples)
        if forward_ms is not None:
            self.history["partial_round"]["forward_ms"] = forward_ms
        try:
            raw = pressure_command([shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta",
                                    "-Command", helper()], self.root, env, 30)
        except PressureFailed as exc:
            try:
                validate(player.pid, live, number, previous, exc.raw, count, samples)
            except RuntimeError:
                pass  # The original watchdog failure always remains fatal.
            points = failure_points(exc, player.pid, live, number, samples)
            if points is not None:
                self.history["partial_round"]["failure_points"] = points
            raise
        report = validate(player.pid, live, number, previous, raw, count, samples)
        if player.poll() is not None:
            raise RuntimeError("pressure owner exited during observation")
        del self.history["partial_round"]
        return report

    def exercise(self, count=3, history=None):
        total = duration(count)
        self.history = history if history is not None else {}
        restart = forward.restart
        if b"usage: iris " not in self.run("--probe-video", rejected=True):
            raise RuntimeError("an ordinary build without devtools is required")
        video, images = make_inputs(self.root, count)
        media = restart.snapshot(video.parent)
        parent = self.root / "profile"
        parent.mkdir()
        selector = ("--profile-dir", parent)
        if self.run(*selector, "--init-profile") != b"iris-next: profile initialized\n":
            raise RuntimeError("profile initialization not confirmed")
        selected = parent / "iris-next"
        restart.check_initialized(selected)
        marker = restart.snapshot(selected)[Path("profile.id")]
        rounds = []
        inputs = [media[p.relative_to(video.parent)][-1].hex() for p in (video, *images)]
        self.history.update(rounds=rounds, requested_rounds=count, input_sha256=inputs)
        with self.window(*selector, "--", video) as player:
            live, previous = self.video(player, total)
            baseline = self.pressure(player, live, 0, previous, count)
            self.history["baseline"] = baseline
            previous = baseline["clock_s"][-1]
            for number in range(1, count + 1):
                path = images[(number - 1) % 3]
                start = time.monotonic_ns()
                if self.run(*selector, "--", path):
                    raise RuntimeError("unexpected forwarding response")
                forwarded = (time.monotonic_ns() - start) // 1_000_000
                report = self.pressure(player, live, number, previous, count, forwarded)
                previous = report["clock_s"][-1]
                rounds.append(dict(report, forward_ms=forwarded))
            survivor = self.video(player, total, {total: (live, previous)})
            self.close(player, {total: survivor}, total)

        if self.run(*selector, "--verify-profile") != b"iris-next: profile verified\n":
            raise RuntimeError("profile lease was not released")
        if (any(self.root.glob("iris-next-dev-*")) or restart.snapshot(video.parent) != media
                or restart.snapshot(selected).get(Path("profile.id")) != marker):
            raise RuntimeError("unexpected fixture, profile identity or session change")
        result = dict(baseline=baseline, rounds=rounds, final_position_s=survivor[1],
                      input_sha256=inputs,
                      rising_after_idle=[k for k in RESOURCES if all(a["idle"][k] < b["idle"][k]
                                         for a, b in zip(rounds, rounds[1:]))])
        if count > 3:
            # Signed differences for re-opening the same file three rounds later.
            result["same_picture_private_delta_bytes"] = [
                dict(round=i, previous_round=i - 3, by_idle_sample=[
                    new["private_bytes"] - old["private_bytes"]
                    for old, new in zip(a["idle_samples"], b["idle_samples"], strict=True)
                ])
                for i, (a, b) in enumerate(zip(rounds[:-3], rounds[3:], strict=True), 4)
            ]
        return result


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def run(binary, count=3, history=None):
    if sys.platform != "win32":
        raise RuntimeError("media pressure requires an idle visible Windows desktop")
    binary = binary.resolve(strict=True)
    if not binary.is_file() or binary.suffix.lower() != ".exe":
        raise RuntimeError("expected an ordinary Iris executable")
    identity = digest(binary)
    if history is not None:
        history["binary_sha256"] = identity
    with tempfile.TemporaryDirectory(prefix="iris-pressure-") as temp:
        root = Path(temp).resolve()
        env = forward.restart.environment("windows", root, os.environ)
        if not env.get("SYSTEMROOT"):
            raise RuntimeError("Windows system directory unavailable")
        result = Trial(binary, root, env).exercise(count, history)
    if identity != digest(binary):
        raise RuntimeError("application changed during trial")
    return dict(result, schema="iris.media-pressure/1", binary_sha256=identity, profile_released=True,
                performance="pending-review",
                unmeasured=["audio", "dropped_frames", "worker_backlog", "textures", "scheduler_priority"])


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--ordinary-bin", type=Path, required=True)
    parser.add_argument("--rounds", type=int, default=3, choices=ROUNDS,
                        help="6 to 8 rounds repeat the album and measure three 1.6 s recovery intervals")
    args = parser.parse_args(argv)
    history = {}
    try:
        report = run(args.ordinary_bin, args.rounds, history)
    except (RuntimeError, OSError, subprocess.SubprocessError) as exc:
        error = str(exc) if isinstance(exc, RuntimeError) else f"Media pressure failure ({type(exc).__name__})"
        if "baseline" in history or "partial_round" in history:
            failure = dict(history, schema="iris.media-pressure-failure/1", status="failed",
                           completed_rounds=len(history["rounds"]))
            if UIA_FAILURE.fullmatch(error):
                failure["uia_error"] = error
            print(json.dumps(failure, sort_keys=True))
        print(error, file=sys.stderr)
        return 1
    print(json.dumps(report, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
