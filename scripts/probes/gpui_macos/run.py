"""Reproduce docs/plugin-workbench/09-gpui-macos.md outside the Iris workspace."""
import argparse
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


SOURCE = Path(__file__).resolve().parent
MODES = ("ax", "video", "svg")


def build(root):
    (root / "src").mkdir()
    shutil.copyfile(SOURCE / "main.rs", root / "src/main.rs")
    shutil.copyfile(SOURCE / "Cargo.lock", root / "Cargo.lock")
    shutil.copyfile(SOURCE / "Cargo.toml.in", root / "Cargo.toml")
    mpv = subprocess.check_output(["brew", "--prefix", "mpv"], text=True).strip()
    objects = []
    for unit in ("bridge", "video"):
        obj = root / (unit + ".o")
        subprocess.run([
            "clang", "-Wall", "-fobjc-arc", "-mmacosx-version-min=15.0",
            "-I" + mpv + "/include", "-c", SOURCE / (unit + ".m"), "-o", obj,
        ], check=True, cwd=root)
        objects.extend(["-C", f"link-arg={obj}"])
    subprocess.run([
        "cargo", "+1.100.0", "rustc", "--locked", "-j", "3", "--target-dir", root / "target",
        "--", *objects, "-l", "framework=AppKit", "-l", "framework=CoreGraphics",
        "-l", "framework=QuartzCore", "-l", "framework=OpenGL", "-l", "objc",
        "-L", "native=" + mpv + "/lib", "-l", "mpv",
    ], check=True, cwd=root)
    return root / "target/debug/iris-gpui-lab"


def fixture(root):
    subprocess.run([
        "ffmpeg", "-loglevel", "error", "-nostdin",
        "-f", "lavfi", "-i", "color=red:size=320x180:rate=24:duration=0.5",
        "-f", "lavfi", "-i", "color=blue:size=320x180:rate=24:duration=0.5",
        "-filter_complex", "[0:v][1:v]concat=n=2:v=1:a=0,loop=loop=29:size=24:start=0",
        "-an", "-c:v", "mpeg4", "-q:v", "2", "fixture.mp4",
    ], check=True, cwd=root)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rounds", type=int, default=1)
    parser.add_argument("--mode", choices=MODES, help="Run just one experiment in isolation")
    args = parser.parse_args()
    if sys.platform != "darwin" or args.rounds < 1:
        parser.error("Requires a macOS desktop and a positive round count")
    modes = (args.mode,) if args.mode else MODES
    with tempfile.TemporaryDirectory(prefix="iris-gpui-") as folder:
        root = Path(folder)
        app = build(root)
        if "video" in modes:
            fixture(root)
        for i in range(args.rounds):
            for mode in modes:
                print(f"round={i + 1} mode={mode}", flush=True)
                result = subprocess.run([app, mode], cwd=root, stdout=subprocess.PIPE,
                                        stderr=subprocess.STDOUT, text=True, timeout=50)
                print(result.stdout, flush=True)
                result.check_returncode()
                if f"complete {mode}" not in result.stdout.splitlines():
                    raise RuntimeError(f"{mode} closed before completing its checks")


if __name__ == "__main__":
    main()
