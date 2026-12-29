"""Run the devtools UI Gallery fault matrix and verify measurements after closure."""
import argparse
from contextlib import closing, contextmanager
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
try:
    from probe_linux_atspi import accessibility_address
    from probe_linux_session import Bus, desktop
    from probe_native_window import environment
    from probe_profile_uia import _command
finally:
    del sys.path[0]


HOST = {"linux-x11": "linux", "linux-wayland": "linux", "macos": "darwin", "windows": "win32"}
ROW = re.compile(
    rb"iris-gallery-faults: seed=49524953 target=(Entity|Name|Callback) frames=([345]) "
    rb"live=([01]) released=([01]) named=([01]) stale=([01]) fresh=1"
)
CLOSED = b"iris-gallery-faults: closed and released 6"
CLEAN = (0, 1, 1, 0)
# Independently require each broken run followed by a clean run on the same schedule.
PAIRS = ((b"Entity", 5, (1, 0, 1, 0)),
         (b"Name", 3, (0, 1, 0, 0)),
         (b"Callback", 4, (0, 1, 1, 1)))


class TrialFailure(RuntimeError):
    """Only expose bounded diagnostics, never the child's environment or logs."""


def validate(status, output, diagnostics):
    if status or any(tag in diagnostics for tag in (
            b"iris-gallery-faults", b"fault trials incomplete", b"panicked at", b"Error:")):
        raise TrialFailure(f"Gallery process failed (exit {status})")
    rows = output.replace(b"\r\n", b"\n").split(b"\n")
    if len(rows) != 8 or rows[-2:] != [CLOSED, b""]:
        raise TrialFailure("missing, duplicate or incomplete Gallery trials")
    for pair, (target, frames, broken) in enumerate(PAIRS):
        for index, expected in enumerate((broken, CLEAN)):
            match = ROW.fullmatch(rows[2 * pair + index])
            if (not match or match[1] != target or int(match[2]) != frames
                    or tuple(map(int, match.groups()[2:])) != expected):
                raise TrialFailure(f"unexpected measurements in trial {2 * pair + index + 1}")
    return output.decode("ascii").replace("\r\n", "\n").rstrip("\n")


@contextmanager
def session_env(root, session):
    if session.startswith("linux-"):
        with desktop(root, session) as (_, env):
            # Turn on accessibility only for the disposable session. Hold the
            # bus for all six windows, including gaps between trials.
            with closing(Bus(accessibility_address(env["DBUS_SESSION_BUS_ADDRESS"]))):
                yield env
    else:
        yield environment(session, root, os.environ)


# AccessKit activates lazily on each new HWND. Request UIA only on this
# process's own window. No desktop searches, key injection or focus actions.
UIA = r"""
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$element = [System.Windows.Automation.AutomationElement]
$scope = [System.Windows.Automation.TreeScope]::Children
$client = [Diagnostics.Process]::GetProcessById([int]$env:IRIS_UIA_PID)
if ($client.MainModule.FileName -ine $env:IRIS_GALLERY_EXE) { throw 'unexpected executable' }
while (!$client.HasExited) {
    $handle = [IntPtr]::Zero
    try {
        $client.Refresh()
        $handle = $client.MainWindowHandle
        if ($handle -ne [IntPtr]::Zero) {
            $window = $element::FromHandle($handle)
            if ($window.Current.ProcessId -ne $client.Id) { throw 'wrong window' }
            $null = $window.FindFirst($scope, [System.Windows.Automation.Condition]::TrueCondition)
        }
    } catch [System.Windows.Automation.ElementNotAvailableException] {
        # The matrix closes a window before opening the next one.
    } catch {
        $client.Refresh()
        if (!$client.HasExited -and $client.MainWindowHandle -eq $handle) { throw }
    }
    Start-Sleep -Milliseconds 30
}
"""


def windows(binary, root, env):
    shell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    with tempfile.TemporaryFile(dir=root) as out, tempfile.TemporaryFile(dir=root) as err:
        child = subprocess.Popen(
            [binary, "--check-faults"], cwd=root, env=env, stdin=subprocess.DEVNULL,
            stdout=out, stderr=err,
        )
        try:
            _command([shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", UIA],
                     root, dict(env, IRIS_UIA_PID=str(child.pid), IRIS_GALLERY_EXE=str(binary)), 70)
            status = child.wait(timeout=3)
            out.seek(0)
            err.seek(0)
            return validate(status, out.read(), err.read())
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=5)


def run(binary, session):
    if HOST.get(session) != sys.platform:
        raise TrialFailure("unsupported Gallery session on this host")
    binary = binary.resolve(strict=True)
    temp_dir = "/tmp" if sys.platform == "linux" else None
    with tempfile.TemporaryDirectory(prefix="iris-faults-", dir=temp_dir) as temp:
        root = Path(temp).resolve()
        with session_env(root, session) as env:
            if session == "windows":
                return windows(binary, root, env)
            result = subprocess.run(
                [binary, "--check-faults"], cwd=root, env=env,
                stdin=subprocess.DEVNULL, capture_output=True, timeout=70,
            )
            return validate(result.returncode, result.stdout, result.stderr)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--bin", required=True, type=Path)
    parser.add_argument("--session", required=True, choices=tuple(HOST))
    args = parser.parse_args(argv)
    try:
        print(run(args.bin, args.session))
    except TrialFailure as exc:
        print(str(exc), file=sys.stderr)
        return 1
    except (OSError, RuntimeError, subprocess.SubprocessError):
        print("Gallery display, bus, timeout or launch failure", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
