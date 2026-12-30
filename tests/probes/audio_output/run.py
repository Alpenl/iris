"""Interactive Devtools trial with a silent PCM fixture and operator-selected outputs.

There is no automatic device selection, OS volume control or hardware action.
The trace checks the application and its media clock. The operator must identify
the physical endpoint and, if requested, disconnect the designated test device.
"""

import argparse
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading
import wave

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
try:
    from probe_native_window import environment, linux_player_environment
finally:
    del sys.path[0]


PREFIX = b"iris-probe: audio-output "
ROW = re.compile(rb"([a-z]{1,16}) ([0-9]{1,6}) ([0-9]{1,6}) ([0-9]{1,2}) "
                 rb"(-1|[0-9]{1,2}) ([0-9]{1,3}) ([0-9]{1,10}) ([a-z0-9-]{1,8})")
ERRORS = {"unavailable", "interference", "rejected", "unverified", "interrupted"}
SECONDS = 90
TIMEOUT = 110


class Trace:
    """Reject out-of-order, partial and unverified traces. Never echo child logs."""

    def __init__(self, unplug):
        self.expected = ["ready", "switched", "moving"]
        if unplug:
            self.expected.extend(("missing", "recovered", "continued"))
        self.previous = None

    def read(self, line):
        if not line.startswith(PREFIX):
            return None
        match = ROW.fullmatch(line[len(PREFIX):].rstrip(b"\r\n"))
        if not match:
            raise RuntimeError("malformed device observation")
        name = match[1].decode("ascii")
        if name in ERRORS:
            raise RuntimeError(f"device observation failed ({name})")
        if not self.expected or name != self.expected[0]:
            raise RuntimeError("unexpected device observation")
        elapsed, position, count, selected, channels, rate = map(int, match.groups()[1:7])
        if elapsed > TIMEOUT * 1000 or position >= SECONDS * 1000 or not 1 <= count <= 65:
            raise RuntimeError("invalid clock or device count")
        if name == "missing":
            if (selected, channels, rate, match[8]) != (-1, 0, 0, b"none"):
                raise RuntimeError("the withdrawn route is still marked active")
        elif (not 0 <= selected < count or match[8] != b"pcm"
              or not 0 < channels <= 255 or not 0 < rate < 2**32):
            raise RuntimeError("a verified PCM route is required")
        if self.previous is None:
            if count < 2 or elapsed:
                raise RuntimeError("no explicit device available")
        else:
            start, before, size, index = self.previous
            dt, advance = elapsed - start, position - before
            if dt < 0 or not -400 <= advance <= dt + 400:
                raise RuntimeError("discontinuous playback clock")
            if name == "switched" and (not selected or selected == index or count != size):
                raise RuntimeError("select a different explicit device")
            if name in ("moving", "continued"):
                if (size, index) != (count, selected) or not 200 <= dt <= 5000 or advance < 250:
                    raise RuntimeError("post-switch playback was not confirmed")
            if name == "missing" and count >= size:
                raise RuntimeError("the output menu did not shrink")
        self.previous = elapsed, position, count, selected
        self.expected.pop(0)
        return (f"{name}  {elapsed} ms elapsed, position {position} ms, "
                f"{count} entries, index {selected}, {channels} ch, {rate} Hz")

    def finish(self, status):
        if status:
            raise RuntimeError("the Devtools process did not exit cleanly")
        if self.expected:
            raise RuntimeError(f"missing observation ({self.expected[0]})")


def write_silence(stream):
    with wave.open(stream, "wb") as clip:
        clip.setparams((2, 2, 48_000, 0, "NONE", "not compressed"))
        chunk = bytes(48_000 * 4)
        for _ in range(SECONDS):
            clip.writeframesraw(chunk)


def child_environment(root, binary, unplug):
    session = {"darwin": "macos", "win32": "windows"}.get(sys.platform)
    if sys.platform == "linux":
        session = "linux-wayland" if os.environ.get("WAYLAND_DISPLAY") else "linux-x11"
    if session is None:
        raise RuntimeError("unsupported desktop")
    env = environment(session, root, os.environ)
    if session.startswith("linux-"):
        env = linux_player_environment(binary, env, os.environ.get("MPV_LIB_DIR"))
    env["IRIS_PROBE_OUTPUT"] = "audio-output-removal" if unplug else "audio-output"
    return env


def observe(child, unplug):
    trace = Trace(unplug)
    timer = threading.Timer(TIMEOUT, child.kill)
    timer.start()
    try:
        for line in iter(lambda: child.stdout.readline(512), b""):
            if len(line) == 512:
                raise RuntimeError("oversized diagnostic line")
            row = trace.read(line)
            if row is None:
                continue
            print(row, flush=True)
            if row.startswith("ready "):
                print("Choose a different, explicit physical test output in Iris.", flush=True)
            if unplug and row.startswith("moving "):
                print("Disconnect only the selected test device. Wait for 'missing'.", flush=True)
            if row.startswith("missing "):
                print("Manually choose a remaining output in Iris.", flush=True)
            if not trace.expected:
                print("Trace complete. Quit this Iris instance now.", flush=True)
        trace.finish(child.wait(timeout=5))
    finally:
        timer.cancel()
        if child.poll() is None:
            child.kill()
        child.wait(timeout=5)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--bin", required=True, type=Path, help="trusted Iris Devtools executable")
    parser.add_argument("--allow-device-probe", required=True, action="store_true",
                        help="allow interactive playback of silent PCM through the current output")
    parser.add_argument("--unplug", action="store_true", help="also test manual removal and reselection")
    args = parser.parse_args(argv)
    if not sys.stdin.isatty():
        raise RuntimeError("interactive confirmation is required")
    word = "UNPLUG" if args.unplug else "TRACE"
    print("This opens a real audio output for 90 seconds of digital silence.")
    print("Use a test machine. Leave the system output and all volume settings unchanged.")
    if args.unplug:
        print("Use only a removable test endpoint you have permission to disconnect.")
    if input(f"Type {word} to start or press Enter to cancel. ") != word:
        raise RuntimeError("cancelled before launch")
    binary = args.bin.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="iris-audio-output-") as directory:
        root = Path(directory).resolve()
        env = child_environment(root, binary, args.unplug)
        options = dict(cwd=root, env=env, stdin=subprocess.DEVNULL,
                       stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        # Devtools-only mode, without file, GUI, or media client.
        check = subprocess.run([binary, "--check-startup", "--private-window"], timeout=10, **options)
        if check.returncode or check.stdout.strip() != b"iris-next-dev: startup ok, private window, idle, closed":
            raise RuntimeError("Devtools startup check failed before playback")
        clip = root / "silence.wav"
        with clip.open("xb") as stream:
            write_silence(stream)
        print("Wait for playback, choose Audio output and effects from More, then wait for 'ready'.", flush=True)
        with subprocess.Popen([binary, "--", clip], **options) as child:
            observe(child, args.unplug)
        if any(root.glob("iris-next-dev-*")):
            raise RuntimeError("temporary profile was not released")
    print("Iris reported a verified output and a moving playback clock. Audibility is untested.")


if __name__ == "__main__":
    try:
        main()
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, EOFError, KeyboardInterrupt, subprocess.SubprocessError):
        sys.exit("Device trial stopped. No complete result.")
