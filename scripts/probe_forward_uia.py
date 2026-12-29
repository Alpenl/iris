"""Check one real local open between ordinary Iris processes on a visible Windows desktop.

Uses only generated silent Y4M files, a fresh profile and owned windows. The
UIA clocks demonstrate playback, not composed pixels or hardware decoding.
"""
import argparse
from contextlib import contextmanager
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

if __package__:
    from . import probe_profile_restart as restart
    from . import probe_profile_uia as profile
else:
    import probe_profile_restart as restart
    import probe_profile_uia as profile


# A one-file open intentionally hides the queue banner. Give each clip a
# distinct duration so opening the original file twice cannot satisfy UIA.
def make_inputs(root):
    folder = root / "media"
    folder.mkdir()
    paths = []
    for name, denominator in (("原窗 A", 9), ("转发 媒体 #2", 5), ("私密 C", 3)):
        path = folder / (name + ".y4m")
        restart.write_clip(path)
        with path.open("r+b") as stream:
            header = stream.readline()
            if header.count(b" F10:1 ") != 1:
                raise RuntimeError("unexpected generated video header")
            stream.seek(0)
            stream.write(header.replace(b" F10:1 ", f" F10:{denominator} ".encode()))
        paths.append(path)
    return paths


# PID, HWND, launch mode, sample number, monotonic milliseconds and UIA clock.
_ROW = re.compile(r"([1-9][0-9]{0,9}) ([1-9][0-9]{0,18}) (normal|private) ([01]) "
                  r"([0-9]{1,6}) ([0-9]{1,3}\.[0-9]{3})/([0-9]{1,3}\.[0-9]{3})")


def validate(pid, expected, output, previous=None):
    previous = previous or {}
    if (type(pid) is not int or pid <= 0 or expected not in ((90,), (90, 50), (30,))
            or not previous.keys() <= set(expected)):
        raise RuntimeError("invalid observation target")
    rows = output.splitlines()
    if len(rows) != len(expected) * 2:
        raise RuntimeError("missing or duplicate window samples")
    first, result = {}, {}
    for index, row in enumerate(rows):
        match = _ROW.fullmatch(row)
        if not match:
            raise RuntimeError("malformed window sample")
        owner, hwnd, mode, number, ms, value, total = match.groups()
        hwnd, ms, value, total = int(hwnd), int(ms), float(value), float(total)
        if (int(owner) != pid or int(number) != index // len(expected)
                or mode != ("private" if expected == (30,) else "normal")
                or total not in expected or not 0 <= value < total):
            raise RuntimeError("wrong process, window mode or playback source")
        if number == "0":
            if total in first or any(prior[0] == hwnd for prior in first.values()):
                raise RuntimeError("duplicate window or media")
            if total in previous:
                original, position = previous[total]
                if hwnd != original or value + 0.05 < position:
                    raise RuntimeError("original playback was replaced or rewound")
            first[total] = hwnd, ms, value
        else:
            original, start, before = first[total]
            elapsed = ms - start
            if (total in result or hwnd != original or not 1200 <= elapsed <= 6000
                    or not 0.4 <= value - before <= elapsed / 1000 + 1.2):
                raise RuntimeError("missing, replaced or stalled playback clock")
            result[total] = hwnd, value
    return result


# A process's MainWindowHandle can change after forwarding. Enumerate only
# its own threads, check each HWND again at use and never activate a window.
UIA = r"""
$ErrorActionPreference = 'Stop'
$stage = 'startup'
try {
    [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
    Add-Type -AssemblyName UIAutomationClient
    Add-Type -AssemblyName UIAutomationTypes
    Add-Type -Namespace IrisForward -Name Frame -MemberDefinition @'
delegate bool Visit(IntPtr window, IntPtr state);
[DllImport("user32.dll")] static extern bool EnumThreadWindows(uint tid, Visit visit, IntPtr state);
[DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out int owner);
[DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
[DllImport("user32.dll")] static extern bool IsIconic(IntPtr hwnd);
[DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr hwnd, uint kind);
public static bool Owned(IntPtr hwnd, int pid) {
    int owner;
    return hwnd != IntPtr.Zero && GetWindowThreadProcessId(hwnd, out owner) != 0
        && owner == pid && IsWindowVisible(hwnd) && GetWindow(hwnd, 4) == IntPtr.Zero;
}
public static bool Ready(IntPtr hwnd, int pid) {
    return Owned(hwnd, pid) && !IsIconic(hwnd);
}
public static IntPtr[] Frames(uint tid, int pid) {
    var frames = new System.Collections.Generic.List<IntPtr>();
    EnumThreadWindows(tid, delegate(IntPtr hwnd, IntPtr unused) {
        if (Owned(hwnd, pid)) frames.Add(hwnd);
        return true;
    }, IntPtr.Zero);
    return frames.ToArray();
}
'@
    $player = [Diagnostics.Process]::GetProcessById([int]$env:IRIS_UIA_PID)
    $null = $player.Handle
    if ($player.SessionId -eq 0) { throw 'interactive session required' }
    $element = [System.Windows.Automation.AutomationElement]
    $types = [System.Windows.Automation.ControlType]
    $scope = [System.Windows.Automation.TreeScope]::Descendants
    $range = [System.Windows.Automation.RangeValuePattern]::Pattern
    $expected = [int]$env:IRIS_UIA_COUNT
    $close = [IntPtr]::new([long]$env:IRIS_UIA_CLOSE)
    $timer = [Diagnostics.Stopwatch]::StartNew()

    function Get-Frames {
        $player.Refresh()
        if ($player.HasExited) { throw 'player exited' }
        foreach ($thread in $player.Threads) {
            [IrisForward.Frame]::Frames($thread.Id, $player.Id)
        }
    }

    function Assert-Owner($frame, $node) {
        if ($player.HasExited -or ![IrisForward.Frame]::Ready($frame, $player.Id) -or
            $node.Current.ProcessId -ne $player.Id) { throw 'wrong owner' }
    }

    function Get-Node($frame, $window, $id) {
        Assert-Owner $frame $window
        $match = [System.Windows.Automation.PropertyCondition]::new($element::AutomationIdProperty, $id)
        $nodes = $window.FindAll($scope, $match)
        if ($nodes.Count -gt 1) { throw 'ambiguous node' }
        if ($nodes.Count -eq 1) {
            Assert-Owner $frame $nodes[0]
            return $nodes[0]
        }
    }

    function Read-Frame($frame) {
        if (![IrisForward.Frame]::Ready($frame, $player.Id)) { throw 'unavailable window' }
        $window = $element::FromHandle($frame)
        $button = Get-Node $frame $window 'transport'
        $bar = Get-Node $frame $window 'position'
        if (!$button -or !$bar -or $button.Current.Name -cnotin '暂停', 'Pause') { return }
        if ($button.Current.ControlType -ne $types::Button -or !$button.Current.IsEnabled -or
            $bar.Current.ControlType -ne $types::Slider -or !$bar.Current.IsEnabled -or
            $bar.Current.Name -cnotin '播放进度', 'Playback position') { throw 'wrong controls' }
        $mode = 'normal'
        $badge = Get-Node $frame $window 'launch-mode'
        if ($badge) {
            if ($badge.Current.ControlType -ne $types::StatusBar -or
                $badge.Current.Name -cnotin '隐私窗口（实验）', 'Private window (experimental)') {
                throw 'unexpected launch mode'
            }
            $mode = 'private'
        }
        $clock = $bar.GetCurrentPattern($range).Current
        if ($clock.Maximum -le 0) { return }
        if ($clock.IsReadOnly -or $clock.Minimum -ne 0) { throw 'invalid clock' }
        Assert-Owner $frame $button
        Assert-Owner $frame $bar
        return [pscustomobject]@{
            Pid = $bar.Current.ProcessId; Frame = $frame.ToInt64(); Mode = $mode
            Millis = $timer.ElapsedMilliseconds; Value = $clock.Value; Total = $clock.Maximum
        }
    }

    if ($close -ne [IntPtr]::Zero) {
        $stage = 'close'
        $frames = @(Get-Frames)
        if ($frames.Count -ne $expected -or $close -notin $frames -or
            ![IrisForward.Frame]::Ready($close, $player.Id)) { throw 'lost close target' }
        $window = $element::FromHandle($close)
        Assert-Owner $close $window
        $peer = $window.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern)
        Assert-Owner $close $window
        $peer.Close()
        while ([IrisForward.Frame]::Owned($close, $player.Id)) {
            if ($timer.ElapsedMilliseconds -gt 8000) { throw 'close timeout' }
            Start-Sleep -Milliseconds 60
        }
        [Console]::WriteLine(('{0} {1} closed' -f $player.Id, $close.ToInt64()))
    } else {
        foreach ($number in 0, 1) {
            $stage = 'sample-' + $number
            if ($number -eq 1) { Start-Sleep -Milliseconds 1600 }
            do {
                $frames = @(Get-Frames)
                if ($frames.Count -gt $expected) { throw 'extra window' }
                $samples = @(foreach ($frame in $frames) { Read-Frame $frame })
                if ($samples.Count -eq $expected) { break }
                if ($number -eq 1 -or $timer.ElapsedMilliseconds -gt 8500) { throw 'missing playback' }
                Start-Sleep -Milliseconds 75
            } while ($true)
            foreach ($sample in $samples) {
                [Console]::WriteLine(([string]::Format([cultureinfo]::InvariantCulture,
                    '{0} {1} {2} {3} {4} {5:F3}/{6:F3}', $sample.Pid, $sample.Frame,
                    $sample.Mode, $number, $sample.Millis, $sample.Value, $sample.Total)))
            }
        }
    }
} catch {
    [Console]::Error.WriteLine(('UIA {0} line {1} {2}' -f $stage, $_.InvocationInfo.ScriptLineNumber,
        $_.Exception.GetBaseException().GetType().Name))
    exit 1
}
"""


class Trial(restart.Player):
    @contextmanager
    def window(self, *args):
        process = subprocess.Popen([self.binary, *args], cwd=self.root, env=self.env,
                                   stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                   stderr=subprocess.DEVNULL)
        try:
            yield process
            if process.wait(timeout=8) != 0:
                raise RuntimeError("owned window process failed during shutdown")
        finally:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=5)

    def _uia(self, player, count, close=0):
        if player.poll() is not None:
            raise RuntimeError("window owner exited early")
        shell = Path(self.env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        env = dict(self.env, IRIS_UIA_PID=str(player.pid), IRIS_UIA_COUNT=str(count),
                   IRIS_UIA_CLOSE=str(close))
        return profile._command(
            [shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", UIA],
            self.root, env, 20,
        )

    def observe(self, player, expected, previous=None):
        report = self._uia(player, len(expected))
        if player.poll() is not None:
            raise RuntimeError("player exited during observation")
        return validate(player.pid, expected, report, previous)

    def close(self, player, windows, duration):
        hwnd = windows[duration][0]
        report = self._uia(player, len(windows), hwnd)
        if report.splitlines() != [f"{player.pid} {hwnd} closed"]:
            raise RuntimeError("unconfirmed window close")

    def exercise(self):
        # No input is supplied to this option. A devtools binary recognizes
        # the command and reports a missing clip instead of rejecting the flag.
        if b"usage: iris " not in self.run("--probe-video", rejected=True):
            raise RuntimeError("an ordinary build without devtools is required")
        first, second, secret = make_inputs(self.root)
        original_media = restart.snapshot(first.parent)
        parent = self.root / "普通资料"
        parent.mkdir()
        selector = ("--profile-dir", parent)
        if self.run(*selector, "--init-profile") != b"iris-next: profile initialized\n":
            raise RuntimeError("profile initialization not confirmed")
        selected = parent / "iris-next"
        restart.check_initialized(selected)
        marker = restart.snapshot(selected)[Path("profile.id")]

        with self.window(*selector, "--", first) as primary:
            original = self.observe(primary, (90,))
            for suffix in ((), ("--verify-profile",)):
                denial = self.run(*selector, *suffix, rejected=True)
                if b"selected profile already in use" not in denial:
                    raise RuntimeError("missing writer conflict")
            for mode in ("--private-window", "--verify-profile"):
                denial = self.run(*selector, mode, "--", secret, rejected=True)
                if b"usage: iris (--profile-dir " not in denial:
                    raise RuntimeError("incompatible profile arguments were not rejected")
            original = self.observe(primary, (90,), original)

            # An ordinary private invocation must actually play in a separate
            # process while the existing writer still owns exactly one window.
            with self.window("--private-window", "--", secret) as private:
                if private.pid == primary.pid:
                    raise RuntimeError("private playback shared the primary process")
                isolated = self.observe(private, (30,))
                original = self.observe(primary, (90,), original)
                self.close(private, isolated, 30)

            # Player.run waits for the actual secondary process, checks its
            # exit status, bounds its lifetime and never retries this gesture.
            if self.run(*selector, "--", second):
                raise RuntimeError("unexpected output from second process")
            pair = self.observe(primary, (90, 50), original)
            self.close(primary, pair, 50)
            survivor = self.observe(primary, (90,), {90: pair[90]})
            self.close(primary, survivor, 90)

        if self.run(*selector, "--verify-profile") != b"iris-next: profile verified\n":
            raise RuntimeError("profile lease was not released")
        if (any(self.root.glob("iris-next-dev-*")) or restart.snapshot(first.parent) != original_media
                or restart.snapshot(selected).get(Path("profile.id")) != marker):
            raise RuntimeError("unexpected change to fixture, identity or session ownership")


def run(binary):
    if sys.platform != "win32":
        raise RuntimeError("forwarding UIA requires a visible Windows desktop")
    binary = binary.resolve(strict=True)
    if not binary.is_file() or binary.suffix.lower() != ".exe":
        raise RuntimeError("expected an ordinary Iris executable")
    with tempfile.TemporaryDirectory(prefix="iris-forward-uia-") as temp:
        root = Path(temp).resolve()
        env = restart.environment("windows", root, os.environ)
        if not env.get("SYSTEMROOT"):
            raise RuntimeError("Windows system directory unavailable")
        Trial(binary, root, env).exercise()
    print("Verified one Windows open, simultaneous playback, private isolation and profile release")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ordinary-bin", type=Path, required=True, help="Iris Next built without devtools")
    try:
        run(parser.parse_args().ordinary_bin)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Forwarding launch or cleanup failed ({type(error).__name__})")
