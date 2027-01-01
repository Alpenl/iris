"""Native Linux and Windows smoke test and desktop dual-window playback trial.

Checks decoded frames handed to a visible window. Actual display output and
OS assistive technology require separate tests.
"""
import argparse
from contextlib import contextmanager, nullcontext
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time


def write_clip(path: Path) -> None:
    # Two five-second YUV 4:2:0 plates, no external encoder or sound device.
    with path.open("xb") as clip:
        clip.write(b"YUV4MPEG2 W96 H64 F10:1 Ip A1:1 C420jpeg\n")
        for y, u, v in ((81, 90, 240), (41, 240, 110)):
            frame = b"FRAME\n" + bytes([y]) * 6144 + bytes([u]) * 1536 + bytes([v]) * 1536
            clip.write(frame * 50)


def environment(session, root, inherited):
    keys = ["LANG", "LC_ALL", "PATH", "SHELL", "USER"]
    if session == "windows":
        keys += ["SYSTEMROOT", "WINDIR", "COMSPEC", "SYSTEMDRIVE", "PROGRAMFILES", "PATHEXT"]
    elif session.startswith("linux-"):
        keys += ["DBUS_SESSION_BUS_ADDRESS", "XDG_RUNTIME_DIR"]
        display = "DISPLAY" if session == "linux-x11" else "WAYLAND_DISPLAY"
        if not inherited.get(display):
            raise RuntimeError(f"no {display} for {session}")
        keys += [display]
        if session == "linux-x11":
            keys += ["XAUTHORITY"]
    env = {k: inherited[k] for k in keys if k in inherited}
    env.update(HOME=str(root), TMPDIR=str(root), TMP=str(root), TEMP=str(root),
               USERPROFILE=str(root), LOCALAPPDATA=str(root), APPDATA=str(root),
               XDG_CACHE_HOME=str(root), XDG_CONFIG_HOME=str(root), XDG_DATA_HOME=str(root))
    if session.startswith("linux-"):
        env.setdefault("XDG_RUNTIME_DIR", str(root))
        env["XDG_SESSION_TYPE"] = session.removeprefix("linux-")
    return env


def linux_player_environment(binary, env, override):
    """Apply the selected development SDK only to the player and inspect its loader."""
    if not override:
        return env
    def has_separator(path):
        return any(c in part for part in path.parts[1:] for c in ":;\r\n")

    folder = Path(override)
    failure = "MPV_LIB_DIR must point to the actual, unambiguous Linux libmpv directory"
    if not folder.is_absolute() or has_separator(folder):
        raise RuntimeError(failure)
    try:
        folder = folder.resolve(strict=True)
        library = folder / "libmpv.so"
        if not library.is_file() or has_separator(folder):
            raise RuntimeError(failure)
        player = dict(env, LD_LIBRARY_PATH=str(folder))
        report = subprocess.run(["ldd", binary], env=dict(player, LC_ALL="C"), capture_output=True,
                                encoding=sys.getfilesystemencoding(), errors="replace", timeout=10)
        matches = re.findall(r"^\s*libmpv\.so(?:\.\d+)* => (.+) \(0x[0-9a-fA-F]+\)\s*$",
                             report.stdout, re.MULTILINE)
        if (report.returncode or "=> not found" in report.stdout or len(matches) != 1
                or not Path(matches[0]).is_absolute() or not library.samefile(matches[0])):
            raise RuntimeError(failure)
    except (OSError, subprocess.SubprocessError, ValueError):
        raise RuntimeError(failure) from None
    return player


@contextmanager
def weston(root):
    """Run Weston nested on the CI job's Xvfb. The player only sees its Wayland socket."""
    env = environment("linux-x11", root, os.environ)
    env["XDG_RUNTIME_DIR"] = str(root)
    socket = root / "wayland-iris"
    args = ["weston", "--backend=x11", "--renderer=pixman", "--no-config", "--idle-time=0",
            "--width=1280", "--height=800", "--socket=" + socket.name]
    with subprocess.Popen(args, env=env, cwd=root, stdout=subprocess.DEVNULL) as process:
        try:
            deadline = time.monotonic() + 12
            while not socket.is_socket():
                if process.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("no Weston session ready")
                time.sleep(0.05)
            yield dict(env, WAYLAND_DISPLAY=socket.name)
            if process.poll() is not None:
                raise RuntimeError("Weston exited during the probe")
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=4)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
                    raise RuntimeError("Weston did not exit on request") from None


def validate(session, returncode, output, diagnostics, root, *, two_windows=False, check_faults=False):
    if returncode or "iris-probe failed:" in diagnostics or "iris-next-dev:" in diagnostics:
        raise RuntimeError(f"native probe failed (exit {returncode})")
    if any(root.glob("iris-next-dev-*")):
        raise RuntimeError("unreleased temporary profile")
    rows = [s.removeprefix("iris-probe: ") for s in output.splitlines() if s.startswith("iris-probe: ")]
    backends = (f"backend {session} hardware", f"backend {session} software")
    if two_windows and session == "macos":
        backends = ("backend macos native",)
    if not rows or rows[0] not in backends:
        raise RuntimeError("wrong display, missing graphics device or incomplete evidence")
    if check_faults:
        if not two_windows or rows[1:4] != [
            "seed 2530 retained entity detected and released",
            "seed 2530 unnamed button rejected and restored",
            "seed 2530 late click rejected and fresh click accepted",
        ]:
            raise RuntimeError("missing or out-of-order seed 2530 fault evidence (build with iris/leak-check)")
        rows = rows[:1] + rows[4:]
    if two_windows:
        if rows[1:] != [
            "new window focused", "both clocks advanced", "second paused alone",
            "second advanced during first close", "first released, second advanced",
            "quit both windows", "shutdown finished",
        ]:
            raise RuntimeError("missing or out-of-order two-window playback, focus or cleanup")
        return
    if len(rows) != 8 or rows[2] != "paused once" or rows[4:] != [
        "time field caret queried", "keyboard focus restored", "resumed once", "shutdown finished",
    ]:
        raise RuntimeError("wrong focus, action count or shutdown sequence")
    for name, row in (("red", rows[1]), ("blue", rows[3])):
        match = re.fullmatch(name + r" frame (\d{1,3}) (\d{1,3}) (\d{1,3})", row)
        if not match:
            raise RuntimeError(f"missing {name} frame")
        r, g, b = map(int, match.groups())
        main, other = (r, b) if name == "red" else (b, r)
        if not 175 <= main <= 255 or max(other, g) > 80:
            raise RuntimeError(f"incorrect {name} frame")


def run(binary, session, nested, *, two_windows=False, check_faults=False):
    if check_faults and not two_windows:
        raise RuntimeError("--check-faults requires --two-windows")
    host = {"windows": "win32", "macos": "darwin"}.get(session, "linux")
    if sys.platform != host or (nested and session != "linux-wayland") or (host == "darwin" and not two_windows):
        raise RuntimeError("wrong host or session for requested native display")
    binary = binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="iris-display-") as temp:
        root = Path(temp).resolve()
        clip = root / "Iris 红 蓝 #1.y4m"
        write_clip(clip)
        with (weston(root) if nested else nullcontext(os.environ)) as inherited:
            env = environment(session, root, inherited)
            if host == "linux":
                env = linux_player_environment(binary, env, os.environ.get("MPV_LIB_DIR"))
            if two_windows:
                env["IRIS_PROBE_OUTPUT"] = "two-windows-faults" if check_faults else "two-windows"
            result = subprocess.run([binary, "--probe-video", clip], env=env, cwd=root, timeout=35,
                                    text=True, encoding="utf-8", errors="replace", capture_output=True)
            for line in (result.stdout + "\n" + result.stderr).splitlines():
                if line.startswith(("iris-probe:", "iris-probe failed:", "iris-next-dev:")):
                    print(line, flush=True)
            validate(session, result.returncode, result.stdout, result.stderr, root,
                     two_windows=two_windows, check_faults=check_faults)
        if two_windows:
            print(f"Verified {session} independent playback, focus, single-window closure and quit")
        else:
            print(f"Verified {session} window, decoded frames, keyboard and cleanup")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True, help="Iris built with --features iris/devtools")
    parser.add_argument("--session", choices=["linux-x11", "linux-wayland", "windows", "macos"], required=True)
    parser.add_argument("--two-windows", action="store_true", help="Check independent playback and close (required on macOS)")
    parser.add_argument("--check-faults", action="store_true",
                        help="Replay seed 2530 with --two-windows and an iris/leak-check build")
    parser.add_argument("--weston", action="store_true", help="launch a private Weston compositor on Xvfb")
    args = parser.parse_args()
    try:
        run(args.bin, args.session, args.weston, two_windows=args.two_windows, check_faults=args.check_faults)
    except (OSError, RuntimeError, subprocess.SubprocessError) as exc:
        sys.exit(str(exc))
