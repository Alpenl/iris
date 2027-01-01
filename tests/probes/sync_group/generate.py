"""Build miniature M3-2l inputs and verify every decoded timestamp and marker.

No capture hardware, private media, network, audio track, or third-party Python
packages. Rebuilds go to a new directory. The default checks the reviewed
inputs against decoded fresh encodes, not muxer-specific file hashes.
"""

import argparse
from decimal import Decimal
import json
from math import isqrt
from pathlib import Path
from struct import pack
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parent
W, H = 64, 48
CAMERAS = (("a", 25, 150, 1000), ("b", 20, 112, 600))
LABELS = b"RSHORELBRWRITIME"


def run(*args, data=None):
    return subprocess.check_output(list(map(str, args)), input=data, timeout=30)


def arm(ms):
    """One repeating flexion. Camera B views the same joints from the back."""
    dy = abs(ms % 1000 - 500) // 20 - 12
    return [(12, 32, 0), (26, 26, 0), (26 + isqrt(225 - dy * dy), 26 + dy, 0)]


def picture(camera, ms):
    image = bytearray(W * H * 3)

    def dot(x, y, color):
        for j in range(y - 1, y + 2):
            start = (j * W + x - 1) * 3
            image[start:start + 9] = color * 3

    # The first, last and side bits detect a missing frame or wrong camera.
    word = 1 | (((ms + 1000) // 10) << 1) | ((camera == "b") << 11) | (1 << 12)
    for i in range(13):
        if word & (1 << i):
            dot(4 + i * 4, 3, b"\xff\xff\xff")
    for (x, y, _), rgb in zip(arm(ms), (b"\x00\x00\xff", b"\x00\xff\x00", b"\xff\x00\x00")):
        dot(x if camera == "a" else W - 1 - x, y, rgb)
    return bytes(image)


def video(path, camera, hz, frames, start):
    data = b"".join(picture(camera, start - 1000 + i * 1000 // hz) for i in range(frames))
    # Remove a half second on B without squeezing the remaining timestamps.
    select = ["-vf", "select='not(between(n,52,61))'"] if camera == "b" else []
    run("ffmpeg", "-nostdin", "-v", "error", "-fflags", "+bitexact", "-f", "rawvideo",
        "-video_size", f"{W}x{H}", "-pixel_format", "rgb24", "-framerate", hz, "-i", "-",
        *select, "-an", "-fps_mode", "vfr", "-c:v", "libx264rgb", "-threads", "1",
        "-flags:v", "+bitexact", "-g", "10", "-preset", "medium", "-qp", "0",
        "-bsf:v", "filter_units=remove_types=6", "-output_ts_offset", f"{start / 1000:.3f}",
        "-fflags", "+bitexact", path, data=data)


def capture():
    """Intel integer C3D, four points, 100 Hz, one 512-byte parameter block."""
    count = 540
    first = 81
    header = pack("<BBHHHHHfHHf", 2, 80, 4, 0, first, first + count - 1, 0, 0.25, 3, 0, 100.0)
    params = bytearray((1, 80, 1, 84))

    def record(group, key, body):
        # Offsets include their own two bytes, then data and a description.
        params.extend(pack("<bb", len(key), group) + key.encode("ascii"))
        params.extend(pack("<H", len(body) + 3) + body + b"\0")

    record(-1, "POINT", b"")
    for name, value in (("USED", 4), ("FRAMES", count), ("DATA_START", 3)):
        record(1, name, pack("<bbH", 2, 0, value))
    for name, value in (("RATE", 100.), ("SCALE", 0.25)):
        record(1, name, pack("<bbf", 4, 0, value))
    record(1, "UNITS", b"\xff\x01\x02mm")
    record(1, "LABELS", b"\xff\x02\x04\x04" + LABELS)
    record(1, "DESCRIPTIONS", b"\xff\x02\x10\x04" + b"".join(
        desc.ljust(16) for desc in (b"shoulder", b"elbow", b"wrist", b"1 mm per ms")))
    record(-2, "ANALOG", b"")
    record(2, "USED", pack("<bbH", 2, 0, 0))
    record(2, "RATE", pack("<bbf", 4, 0, 0.))
    record(2, "GEN_SCALE", pack("<bbf", 4, 0, 1.))
    if len(params) + 2 > 512:
        raise ValueError("parameter block overflow")
    raw = bytearray(header.ljust(512, b"\0")) + params.ljust(512, b"\0")
    for i in range(count):
        ms = i * 10 - 200
        for joint, (x, y, z) in enumerate(arm(ms)):
            if joint == 2 and 3400 <= ms < 3600:
                raw.extend(pack("<hhhh", 0, 0, 0, -1))
            else:
                raw.extend(pack("<hhhh", x * 40, y * 40, z * 40, 0))
        raw.extend(pack("<hhhh", ms * 4, 0, 0, 0))
    return raw.ljust((len(raw) + 511) // 512 * 512, b"\0")


def read_video(path, camera, hz, frames, start):
    result = run("ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
                 "frame=pts_time", "-of", "json", path)
    pts = [Decimal(f["pts_time"]) * 1000 for f in json.loads(result)["frames"]]
    expected = [start + n * 1000 // hz for n in range(frames)
                if camera != "b" or not 3200 <= start + n * 1000 // hz < 3700]
    pixels = run("ffmpeg", "-nostdin", "-v", "error", "-i", path, "-fps_mode", "passthrough",
                 "-pix_fmt", "rgb24", "-f", "rawvideo", "-")
    if pts != expected or len(pixels) != W * H * 3 * len(expected):
        raise ValueError(f"{camera} incorrect time base, length or discontinuity")
    for index, stamp in enumerate(expected):
        offset = index * W * H * 3
        if pixels[offset:offset + W * H * 3] != picture(camera, stamp - 1000):
            raise ValueError(f"{camera} incorrect pixels at source {stamp} ms")
    return len(pts)


def generate(folder):
    for spec in CAMERAS:
        video(folder / f"camera-{spec[0]}.mkv", *spec)
    (folder / "arm.c3d").write_bytes(capture())


def check(folder):
    counts = {c[0]: read_video(folder / f"camera-{c[0]}.mkv", *c) for c in CAMERAS}
    if (folder / "arm.c3d").read_bytes() != capture():
        raise ValueError("C3D inputs differ from the synthetic motion")
    print(json.dumps({"decoded_frames": counts, "c3d_frames": 540, "invalid_wrists": 20}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--create", type=Path, help="write a new fixture directory")
    args = parser.parse_args()
    if args.create:
        args.create.mkdir()
        generate(args.create)
        check(args.create)
    else:
        with tempfile.TemporaryDirectory() as work:
            generate(Path(work))
            check(Path(work))
        check(ROOT)
