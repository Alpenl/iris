"""Run the devtools UI Gallery fault matrix and verify measurements after closure."""
import argparse
from contextlib import closing, contextmanager
import ctypes as c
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
    from probe_native_window import environment, linux_player_environment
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


@contextmanager
def phase(stage):
    """Keep the failing boundary. Paths, raw exceptions and tool output stay local."""
    try:
        yield
    except TrialFailure:
        raise
    except (OSError, RuntimeError, subprocess.SubprocessError) as exc:
        detail = "failure"
        if isinstance(exc, subprocess.TimeoutExpired) or str(exc) == "profile probe timed out":
            detail = "timeout"
        elif isinstance(exc, OSError):
            code = getattr(exc, "winerror", None) or exc.errno
            detail = f"OS error {code}" if type(code) is int else "OS error"
        elif stage == "Windows UIA watchdog":
            match = re.fullmatch(
                r"UIA (assembly|attach|identity|handle|provider|children) line [0-9]+ [a-zA-Z]+", str(exc)
            )
            if match:
                detail = match[1] + " failure"
        raise TrialFailure(f"Gallery {stage} {detail}") from None


WINDOWS_STATUS = {
    0xC000007B: "STATUS_INVALID_IMAGE_FORMAT",
    0xC0000135: "STATUS_DLL_NOT_FOUND",
    0xC0000139: "STATUS_ENTRYPOINT_NOT_FOUND",
    0xC0000142: "STATUS_DLL_INIT_FAILED",
}
RUST_FAILURE = {
    b"cannot open gallery": "window creation",
    b"no live accessibility tree with a focused submit button": "accessibility activation or focus",
    b"replacement button is not ready": "replacement control",
    b"queued callback was discarded": "callback cancelled",
    b"queued callback missed its deadline": "callback timeout",
    b"window closure unconfirmed": "window closure",
    b"entity survived cleanup or lacked exactly one release": "entity release",
    b"injected fault escaped detection": "missed injection",
    b"inconsistent or multiple failures": "inconsistent observations",
    b"unexpected failure": "unexpected fault",
}


def progress(status, output, diagnostics):
    count = min(6, sum(bool(ROW.fullmatch(line)) for line in output.splitlines()))
    message = f"exit {status}" if status is not None else "still running at watchdog stop"
    if status is not None and (code := status & 0xFFFFFFFF) in WINDOWS_STATUS:
        message += f" 0x{code:08x} {WINDOWS_STATUS[code]}"
    for line in diagnostics.splitlines():
        if line.startswith(b"iris-gallery-faults failed: "):
            reason = RUST_FAILURE.get(line.removeprefix(b"iris-gallery-faults failed: "), "trial failure")
            message += f", {reason}"
            break
    return f"{message}, {count}/6 trial rows"


def validate(status, output, diagnostics):
    if status or any(tag in diagnostics for tag in (
            b"iris-gallery-faults", b"fault trials incomplete", b"panicked at", b"Error:")):
        raise TrialFailure(f"Gallery process failed ({progress(status, output, diagnostics)})")
    rows = output.replace(b"\r\n", b"\n").split(b"\n")
    if len(rows) != 8 or rows[-2:] != [CLOSED, b""]:
        raise TrialFailure(f"missing, duplicate or incomplete Gallery trials ({progress(status, output, diagnostics)})")
    for pair, (target, frames, broken) in enumerate(PAIRS):
        for index, expected in enumerate((broken, CLEAN)):
            match = ROW.fullmatch(rows[2 * pair + index])
            if (not match or match[1] != target or int(match[2]) != frames
                    or tuple(map(int, match.groups()[2:])) != expected):
                raise TrialFailure(f"unexpected measurements in trial {2 * pair + index + 1}")
    return output.decode("ascii").replace("\r\n", "\n").rstrip("\n")


@contextmanager
def session_env(root, session, binary=None):
    if session.startswith("linux-"):
        with phase("Linux desktop"), desktop(root, session) as (_, env):
            # Turn on accessibility only for the disposable session. Hold the
            # bus for all six windows, including gaps between trials.
            with phase("Linux accessibility bus"):
                if not env.get("DBUS_SESSION_BUS_ADDRESS"):
                    raise TrialFailure("Gallery Linux accessibility bus unavailable")
                with closing(Bus(accessibility_address(env["DBUS_SESSION_BUS_ADDRESS"]))):
                    if binary is not None:
                        with phase("Linux library environment"):
                            env = linux_player_environment(binary, env, os.environ.get("MPV_LIB_DIR"))
                    yield env
    else:
        yield environment(session, root, os.environ)


# AccessKit activates lazily on each new HWND. Request UIA only on this
# process's own window. No desktop searches, key injection or focus actions.
UIA = r"""
$ErrorActionPreference = 'Stop'
$stage = 'assembly'
try {
    Add-Type -AssemblyName UIAutomationClient
    Add-Type -AssemblyName UIAutomationTypes
    $element = [System.Windows.Automation.AutomationElement]
    $scope = [System.Windows.Automation.TreeScope]::Children
    $stage = 'attach'
    $client = [Diagnostics.Process]::GetProcessById([int]$env:IRIS_UIA_PID)
    $stage = 'identity'
    if ($client.MainModule.FileName -ine $env:IRIS_GALLERY_EXE) { throw 'unexpected executable' }
    while (!$client.HasExited) {
        $stage = 'handle'
        $handle = [IntPtr]::Zero
        try {
            $client.Refresh()
            $handle = $client.MainWindowHandle
            if ($handle -ne [IntPtr]::Zero) {
                $stage = 'provider'
                $window = $element::FromHandle($handle)
                if ($window.Current.ProcessId -ne $client.Id) { throw 'wrong window' }
                $stage = 'children'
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
} catch {
    [Console]::Error.WriteLine("UIA $stage line $($_.InvocationInfo.ScriptLineNumber) $($_.Exception.GetType().Name)")
    exit 1
}
"""


def power_context():
    # Read only two coarse flags from SYSTEM_POWER_STATUS. Do not wake,
    # unlock, change power policy or record battery lifetime or capacity.
    if os.name == "nt":
        try:
            status = (c.c_ubyte * 12)()
            if c.windll.kernel32.GetSystemPowerStatus(c.byref(status)):
                ac = {0: "offline", 1: "online"}.get(status[0], "unknown")
                saver = {0: "off", 1: "on"}.get(status[3], "unknown")
                return f"ac={ac} saver={saver}"
        except (AttributeError, OSError):
            pass
    return "power=unknown"


def layout(binary):
    # These are placement hints only. Neither an import nor a loaded
    # module can be inferred from a file existing next to another binary.
    def mpv(directory):
        try:
            present = any((directory / name).is_file() for name in ("mpv-2.dll", "libmpv-2.dll"))
            return "yes" if present else "no"
        except OSError:
            return "unknown"

    folder = binary.parent
    if folder.name.lower() == "examples":
        return f"layout=examples mpv-beside={mpv(folder)} mpv-parent={mpv(folder.parent)}"
    return f"layout=other mpv-beside={mpv(folder)}"


def watch_windows(child, binary, root, env):
    status = problem = None
    try:
        with phase("Windows UIA watchdog"):
            if not env.get("SYSTEMROOT"):
                raise TrialFailure("Gallery Windows UIA missing system root")
            shell = Path(env["SYSTEMROOT"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
            _command([shell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Mta", "-Command", UIA],
                     root, dict(env, IRIS_UIA_PID=str(child.pid), IRIS_GALLERY_EXE=str(binary)), 70)
        with phase("Windows child shutdown"):
            status = child.wait(timeout=3)
    except TrialFailure as error:
        # The loader can exit before PowerShell even resolves the PID.
        # Preserve that code instead of reporting only the attach error.
        problem = error
    finally:
        with phase("Windows child cleanup"):
            if status is None:
                status = child.poll()
            if status is None:
                child.kill()
                child.wait(timeout=5)
    return status, problem


def windows(binary, root, env):
    try:
        with phase("Windows report files"), tempfile.TemporaryFile(dir=root) as out, \
                tempfile.TemporaryFile(dir=root) as err:
            with phase("Windows launch"):
                child = subprocess.Popen(
                    [binary, "--check-faults"], cwd=root, env=env, stdin=subprocess.DEVNULL,
                    stdout=out, stderr=err,
                )
            status, problem = watch_windows(child, binary, root, env)
            out.seek(0)
            err.seek(0)
            output, diagnostics = out.read(), err.read()
            if problem and status:
                raise TrialFailure(f"Gallery process failed ({progress(status, output, diagnostics)}). {problem}")
            if problem:
                raise TrialFailure(f"{problem} ({progress(status, output, diagnostics)})")
            return validate(status, output, diagnostics)
    except TrialFailure as error:
        raise TrialFailure(f"{error} ({layout(binary)} {power_context()})") from None


def run(binary, session):
    if HOST.get(session) != sys.platform:
        raise TrialFailure("unsupported Gallery session on this host")
    stage = "binary lookup"
    if session == "windows":
        stage += " (check the build profile and examples/ui_gallery.exe)"
    with phase(stage):
        binary = binary.resolve(strict=True)
        if not binary.is_file():
            raise TrialFailure(f"Gallery {stage} requires a file")
    temp_dir = "/tmp" if sys.platform == "linux" else None
    with phase("temporary directory"), tempfile.TemporaryDirectory(prefix="iris-faults-", dir=temp_dir) as temp:
        root = Path(temp).resolve()
        with session_env(root, session, binary) as env:
            if session == "windows":
                return windows(binary, root, env)
            with phase("launch or execution"):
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
        print("Gallery runner failed outside a trial stage", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
