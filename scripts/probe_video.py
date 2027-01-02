"""M0-3c/d macOS window probe. Generate the only input, never accept personal media."""
import argparse
from pathlib import Path
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time


def make_clip(path: Path) -> None:
    ffmpeg = shutil.which("ffmpeg")
    if not ffmpeg:
        raise RuntimeError("ffmpeg with the libx264 and AAC encoders is required")
    command = [
        ffmpeg, "-nostdin", "-v", "error",
        "-f", "lavfi", "-i", "color=c=red:size=640x360:duration=5:rate=24",
        "-f", "lavfi", "-i", "color=c=blue:size=640x360:duration=5:rate=24",
        "-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo:d=10",
        "-filter_complex", "[0:v][1:v]concat=n=2:v=1:a=0,"
        "drawbox=x=0:y=26:w=iw:h=100:color=lime:t=fill,drawbox=x=0:y=236:w=iw:h=100:color=yellow:t=fill[v]",
        "-map", "[v]", "-map", "2:a", "-map", "2:a",
        "-disposition:a:0", "default", "-disposition:a:1", "0",
        "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "24", "-c:a", "aac",
        "-movflags", "+faststart", str(path),
    ]
    subprocess.run(command, check=True, timeout=30, stdout=subprocess.DEVNULL)


def validate(returncode: int, output: str, diagnostics: str, profile: Path, mode: str | None = None) -> str:
    combined = output + "\n" + diagnostics
    if returncode or "iris-probe failed:" in combined or "iris-next-dev:" in combined:
        raise RuntimeError(f"video probe failed (exit {returncode})")
    if any(profile.glob("iris-next-dev-*")):
        raise RuntimeError("unreleased temporary profile")
    rows = [row.removeprefix("iris-probe: ") for row in output.splitlines()
            if row.startswith("iris-probe: ") and not row.startswith("iris-probe: tick ")]
    outputs = [row for row in rows if row.startswith("output ")]
    if mode is None or mode == "release":
        if outputs == ["output software"] * 2:
            raise RuntimeError(
                "unexpected software fallback; pass --require-software to verify software output explicitly"
            )
        if outputs != ["output iosurface"] * 2:
            raise RuntimeError("unexpected or inconsistent video backend")
        backend = "iosurface"
    elif mode == "loss":
        if outputs != ["output iosurface", "output software"]:
            raise RuntimeError("missing native-to-software recovery")
        backend = "iosurface -> software"
    elif mode not in ("iosurface", "software") or outputs != ["output " + mode] * 2:
        raise RuntimeError("wrong video backend")
    else:
        backend = mode
    expected = ["created", "red", "orientation", outputs[0], "AXButton pressed", "paused once", "AX volume 37",
                "slider drag isolated", "AX position 3 to 1.5",
                "default speed 120 reset 100", "audio 2/2 speed 120 volume 37 seek +5", "AX modal", "overlay", "native composition committed and AX text verified", "blue", "orientation",
                "speed reset", "keyboard resumed once", "hold right 300 restored 100", "retired AX cancel rejected", "cancel restored focus",
                "ended progress 100", "AX replayed once"]
    if mode == "loss":
        expected += ["injected surface loss", "software offer ready", "orientation", "recovered in place"]
    elif mode == "release":
        expected.append("injected release failure")
    expected += ["reopened", "orientation", outputs[1]]
    if mode == "release":
        expected.append("AX release pending")
    expected += ["delayed release", "shutdown finished"]
    if len(rows) != len(expected):
        raise RuntimeError("missing or duplicated window evidence")
    for name, row in zip(expected, rows, strict=True):
        if name == "orientation":
            if not re.fullmatch(r"orientation(?: [0-9]{1,3}){6}", row):
                raise RuntimeError("missing upper and lower samples")
            r, g, b, r2, g2, b2 = map(int, row.split()[1:])
            if max(r, b, b2) > 80 or min(g, r2, g2) < 175 or max(g, r2, g2) > 255:
                raise RuntimeError("expected green above, yellow below")
        elif name in ("red", "overlay", "blue", "reopened"):
            match = re.fullmatch(name + r" (\d{1,3}) (\d{1,3}) (\d{1,3})", row)
            if not match:
                raise RuntimeError(f"invalid {name} sample")
            r, g, b = map(int, match.groups())
            if name == "overlay":
                if not 8 <= max(r, g, b) <= 100:
                    raise RuntimeError("incorrect overlay sample")
                continue
            main, other = (r, b) if name in ("red", "reopened") else (b, r)
            if not 175 <= main <= 255 or max(other, g) > 80:
                raise RuntimeError(f"incorrect {name} sample")
        elif row != name:
            raise RuntimeError(f"expected {name}")
    return backend


def last_milestone(output: bytes | None) -> str:
    # Report a fixed label only. TimeoutExpired includes the full command and
    # raw streams, which may also contain absolute paths and driver diagnostics.
    milestones = (
        "created", "AXButton pressed", "paused once", "AX volume 37",
        "slider drag isolated", "AX position 3 to 1.5", "default speed 120 reset 100",
        "AX modal", "native composition committed and AX text verified",
        "keyboard resumed once", "hold right 300 restored 100", "retired AX cancel rejected",
        "cancel restored focus", "ended progress 100", "AX replayed once",
        "injected surface loss", "software offer ready", "recovered in place",
        "injected release failure", "output iosurface",
        "output software", "AX release pending", "delayed release", "shutdown finished",
    )
    for line in reversed((output or b"").decode("utf-8", errors="replace").splitlines()):
        if line.startswith("iris-probe: ") and line[12:] in milestones:
            return line[12:]
    return "no milestone"


def run(binary: Path, mode: str | None = None) -> None:
    if sys.platform != "darwin":
        raise RuntimeError("the native window probe currently requires macOS 14.4+ and a visible desktop")
    binary = binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="iris-window-") as temp:
        home = Path(temp).resolve()
        clip = home / "Iris 红 蓝 #1.mp4"
        make_clip(clip)
        env = {key: os.environ[key] for key in ("LANG", "PATH", "LC_ALL", "SHELL", "USER") if key in os.environ}
        env.update(TMPDIR=str(home) + "/", HOME=str(home), XDG_CONFIG_HOME=str(home), XDG_CACHE_HOME=str(home))
        if mode in ("software", "loss", "release"):
            env["IRIS_PROBE_OUTPUT"] = mode
        started = time.monotonic()
        try:
            result = subprocess.run([binary, "--probe-video", clip], cwd=home, env=env, capture_output=True,
                                    text=True, encoding="utf-8", errors="replace", timeout=35)
        except subprocess.TimeoutExpired as error:
            raise RuntimeError(f"video probe timed out after 35s ({last_milestone(error.stdout)})") from None
        elapsed = time.monotonic() - started
        for line in (result.stdout + "\n" + result.stderr).splitlines():
            if line.startswith(("iris-probe:", "iris-probe failed:", "iris-next-dev:")):
                print(line)
        backend = validate(result.returncode, result.stdout, result.stderr, home, mode)
        print(f"Verified macOS synthetic H.264 window ({backend}) and cleanup in {elapsed:.2f}s")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True, help="Iris built with --features devtools")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--require-surface", dest="mode", action="store_const", const="iosurface",
                       help="Fail unless both opens actually present a native surface")
    modes.add_argument("--require-software", dest="mode", action="store_const", const="software",
                       help="Detach the native endpoint before playback and verify both software frames")
    modes.add_argument("--simulate-surface-loss", dest="mode", action="store_const", const="loss",
                       help="Inject a lost endpoint after playback and reopen in software")
    modes.add_argument("--simulate-release-error", dest="mode", action="store_const", const="release",
                       help="Report one failed cleanup and verify a subsequent open can proceed")
    args = parser.parse_args()
    try:
        run(args.bin, args.mode)
    except (OSError, RuntimeError, subprocess.SubprocessError) as exc:
        sys.exit(str(exc))
