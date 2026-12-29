"""Devtools-only M2-2e. Decode actual exports of the existing video probe in an isolated profile."""

import argparse
from contextlib import nullcontext
from hashlib import sha256
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
try:
    from probe_native_window import environment, linux_player_environment, weston
    from probe_video import make_clip
finally:
    del sys.path[0]


def decode(path, width, height):
    if path.is_symlink() or not path.is_file() or not 0 < path.stat().st_size < 2_000_000:
        raise RuntimeError("missing, linked or oversized capture")
    data = path.read_bytes()
    png = path.suffix == ".png"
    if png:
        if not data.startswith(b"\x89PNG\r\n\x1a\n") or data[24:26] != b"\x08\x06":
            raise RuntimeError("expected 8-bit RGBA PNG")
    elif not (data.startswith(b"\xff\xd8") and data.endswith(b"\xff\xd9")):
        raise RuntimeError("expected JPEG")
    # Decode separately from Iris's image crate. A width/height swap must fail
    # even when the byte count would be identical.
    result = subprocess.run([
        "ffmpeg", "-nostdin", "-v", "error", "-xerror", "-protocol_whitelist", "pipe",
        "-f", "image2pipe", "-c:v", "png" if png else "mjpeg", "-max_pixels", "230400", "-i", "pipe:0",
        "-frames:v", "1", "-pix_fmt", "rgba", "-c:v", "pam", "-f", "image2pipe", "pipe:1",
    ], input=data, capture_output=True, check=True, timeout=10)
    header, _, pixels = result.stdout.partition(b"ENDHDR\n")
    if (not header.startswith(f"P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 4\n".encode())
            or len(pixels) != width * height * 4 or pixels[3::4] != b"\xff" * (width * height)):
        raise RuntimeError("wrong dimensions or nonopaque output")
    return pixels


def plate(pixels):
    for y, color in [(8, (1, 0, 0)), (78, (0, 1, 0)), (180, (1, 0, 0)),
                     (286, (1, 1, 0)), (350, (1, 0, 0))]:
        for x in (60, 320, 580):
            i = (y * 640 + x) * 4
            if any(abs(actual - wanted * 255) > 75
                   for actual, wanted in zip(pixels[i:i + 3], color, strict=True)):
                raise RuntimeError("wrong plate, orientation or RGB channel order")


def captions(bare, both):
    # Primary is white below. Secondary is warm above. Both have an
    # independent black background at 191/255 opacity. Ignore font outlines.
    ink = [0, 0]
    shade = [0, 0]
    for i in range(0, len(bare), 4):
        if bare[i:i + 4] == both[i:i + 4]:
            continue
        y, x = divmod(i // 4, 640)
        if not 160 <= x < 480 or 120 <= y < 240:
            raise RuntimeError("caption modified pixels outside its band")
        lower = int(y >= 240)
        r, g, b = both[i:i + 3]
        if all((v * 64 + 127) // 255 == w for v, w in zip(bare[i:i + 3], (r, g, b), strict=True)):
            shade[lower] += 1
        if lower and min(r, g, b) >= 205 and max(r, g, b) - min(r, g, b) <= 25:
            ink[1] += 1
        elif not lower and r > 180 and r - b > 40 and g - b > 20 and b > 100:
            ink[0] += 1
    if min(ink) < 4 or min(shade) < 12:
        raise RuntimeError("missing or swapped primary/secondary text or incorrect alpha blending")


def crop_size(w, h, viewport):
    x, y = viewport
    return (min(w, max(1, math.floor(h * x / y + 0.5))),
            min(h, max(1, math.floor(w * y / x + 0.5))))


def compare_crop(bare, image, size, turned):
    w, h = size
    original_w, original_h = (360, 640) if turned else (640, 360)
    left, top = (original_w - w) // 2, (original_h - h) // 2
    for y in range(h):
        for x in range(w):
            sx, sy = left + x, top + y
            if turned:
                sx, sy = sy, 359 - sx  # inverse clockwise quarter-turn
            a = (sy * 640 + sx) * 4
            b = (y * w + x) * 4
            if bare[a:a + 4] != image[b:b + 4] and any(
                    abs(bare[a + k] - image[b + k]) > 2 for k in range(4)):
                raise RuntimeError("crop did not retain the centered pixels in display order")


def verify_exports(folder, viewport):
    expected = {"bare": {"Iris-frame.png", "Iris-frame.jpg"}, "both": {"Iris-frame.png"},
                "crop": {"Iris-frame.png"}, "turned": {"Iris-frame.png"}, "cancelled": set()}
    if folder.is_symlink() or {p.name for p in folder.iterdir()} != expected.keys():
        raise RuntimeError("unexpected or missing capture directories")
    for name, names in expected.items():
        group = folder / name
        if group.is_symlink() or {p.name for p in group.iterdir()} != names:
            raise RuntimeError("cancelled write, missing export or staging residue")
    bare = decode(folder / "bare/Iris-frame.png", 640, 360)
    plate(bare)
    plate(decode(folder / "bare/Iris-frame.jpg", 640, 360))
    captions(bare, decode(folder / "both/Iris-frame.png", 640, 360))
    for name, width, height in (("crop", 640, 360), ("turned", 360, 640)):
        size = crop_size(width, height, viewport)
        image = decode(folder / name / "Iris-frame.png", *size)
        compare_crop(bare, image, size, name == "turned")


def validate(result, session, output):
    if result.returncode or any(marker in stream for stream in (result.stdout, result.stderr)
                                for marker in (b"iris-probe failed:", b"iris-next-dev:")):
        raise RuntimeError("capture trial failed")
    rows = [s.removeprefix(b"iris-probe: ") for s in result.stdout.splitlines() if s.startswith(b"iris-probe: ")]
    backends = {f"backend {session} {v}".encode() for v in ("hardware", "software")}
    if session == "macos":
        backends = {b"backend macos native"}
    if len(rows) != 3 or rows[0] not in backends or rows[2] != b"capture cancelled and conflict refused":
        raise RuntimeError("missing, repeated or out-of-order window evidence")
    match = re.fullmatch(rb"capture (software|iosurface) ([0-9]{1,5}(?:\.[0-9]{1,9})?) ([0-9]{1,5}(?:\.[0-9]{1,9})?)", rows[1])
    if not match or match[1].decode() != output:
        raise RuntimeError("unexpected capture surface")
    size = tuple(map(float, match.groups()[1:]))
    if not all(1 <= n <= 65536 for n in size):
        raise RuntimeError("invalid viewport")
    return size


def run(binary, session, output, nested):
    host = {"macos": "darwin", "windows": "win32"}.get(session, "linux")
    if (sys.platform != host or nested and session != "linux-wayland"
            or output == "iosurface" and session != "macos"):
        raise RuntimeError("wrong desktop or surface")
    binary = binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="iris-capture-") as temp:
        root = Path(temp).resolve()
        clip = root / "capture.mp4"
        make_clip(clip)
        original = sha256(clip.read_bytes()).digest()
        with (weston(root) if nested else nullcontext(os.environ)) as inherited:
            env = environment(session, root, inherited)
            if host == "linux":
                env = linux_player_environment(binary, env, os.environ.get("MPV_LIB_DIR"))
            env["IRIS_PROBE_OUTPUT"] = "capture-software" if output == "software" else "capture"
            options = dict(env=env, cwd=root, stdin=subprocess.DEVNULL, capture_output=True)
            check = subprocess.run([binary, "--check-startup", "--private-window"], timeout=10, **options)
            if check.returncode or check.stdout.strip() != b"iris-next-dev: startup ok, private window, idle, closed":
                raise RuntimeError("use an Iris devtools build")
            result = subprocess.run([binary, "--", clip], timeout=45, **options)
            viewport = validate(result, session, output)
        if any(root.glob("iris-next-dev-*")) or clip.is_symlink() or sha256(clip.read_bytes()).digest() != original:
            raise RuntimeError("temporary profile leaked or source changed")
        verify_exports(root / "frames", viewport)
    print(f"Verified {session} {output} PNG/JPEG, captions, crop, rotation, revocation and conflict")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--bin", type=Path, required=True, help="Iris built with devtools")
    parser.add_argument("--session", choices=("macos", "windows", "linux-wayland", "linux-x11"), required=True)
    parser.add_argument("--output", choices=("software", "iosurface"), default="software")
    parser.add_argument("--weston", action="store_true")
    args = parser.parse_args()
    try:
        run(args.bin, args.session, args.output, args.weston)
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as exc:
        sys.exit(str(exc))
