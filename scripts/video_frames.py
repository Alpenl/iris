"""Deterministic local H.264/AAC motion clips with a 10-bit, frame-accurate visual witness."""

import json
import math
from pathlib import Path
import subprocess
import tempfile

if __package__:
    from . import performance as perf, photo_frames
else:
    import performance as perf
    import photo_frames

FPS, SECONDS = 60, 16
CASES = {"1080p60": (1920, 1080, 5100), "2160p60": (3840, 2160, 14300)}
PALETTE = {"R": (237, 38, 40), "G": (40, 223, 76), "B": (34, 59, 237), "Y": (237, 214, 40)}
GUARDS = {"1080p60": "BY", "2160p60": "YB"}
CENTERS = tuple(0.225 + 0.05 * i for i in range(12))


def colors(image, rect, window_width, case):
    """Map the swatches through video letterboxing and the screenshot scale."""
    x, y, width, height = rect
    w, h, _ = CASES[case]
    fit = min(width / w, height / h)
    scale = image.width / window_width
    cy = (y + height / 2 - h * fit * .15) * scale
    return [list(photo_frames.pixel(image, (x + width / 2 + w * fit * (c - .5)) * scale, cy))
            for c in CENTERS]


def marker(rgb, case):
    """Reject ambiguous/stale pixels. Each clip has unique left/right guard colors."""
    if len(rgb) != 12 or any(len(p) != 3 for p in rgb):
        return None
    codes = []
    for sample in rgb:
        matching = [key for key, color in PALETTE.items() if math.dist(color, sample) <= 95]
        if len(matching) != 1:
            return None
        codes.append(matching[0])
    if codes[0] + codes[-1] != GUARDS[case] or set(codes[1:-1]) - set("RG"):
        return None
    n = sum((color == "G") << i for i, color in enumerate(codes[1:-1]))
    return n if n < FPS * SECONDS else None


def filters(case):
    w, h, _ = CASES[case]
    left, right = GUARDS[case]
    args = []
    for col, hue in enumerate(left + "R" * 10 + right):
        box = f"drawbox=x={w // 5 + col * (w // 20)}:y={h * 3 // 10}:w={w // 20}:h={h // 10}:t=fill:c=0x"
        args.append(box + bytes(PALETTE[hue]).hex())
        if 1 <= col <= 10:
            args.append(box + bytes(PALETTE["G"]).hex() + f":enable='bitand(n,{1 << (col - 1)})'")
    return ",".join(args)


def encode(path, case):
    w, h, k = CASES[case]
    subprocess.run([
        "ffmpeg", "-v", "error", "-nostdin", "-n", "-filter_threads", "1",
        "-f", "lavfi", "-i", f"testsrc2=s={w}x{h}:r={FPS}:d={SECONDS}",
        "-f", "lavfi", "-i", f"anullsrc=r=48000:cl=stereo:d={SECONDS}", "-vf", filters(case),
        "-c:v", "libx264", "-threads:v", "3", "-preset", "veryfast", "-pix_fmt", "yuv420p",
        "-g", "120", "-sc_threshold", "0", "-b:v", f"{k}k", "-maxrate", f"{k}k", "-bufsize", f"{2*k}k",
        "-c:a", "aac", "-b:a", "96k", "-movflags", "+faststart", "-fs", "46000000", str(path),
    ], check=True, timeout=210)


def check_streams(streams, case):
    w, h, _ = CASES[case]
    video = dict(codec_type="video", codec_name="h264", width=w, height=h, pix_fmt="yuv420p",
                 avg_frame_rate=f"{FPS}/1", nb_frames=str(FPS * SECONDS))
    audio = dict(codec_type="audio", codec_name="aac", sample_rate="48000", channels=2)
    for actual, required in zip(streams, (video, audio), strict=True):
        if not required.items() <= actual.items() or not math.isclose(float(actual["duration"]), SECONDS, abs_tol=.025):
            raise ValueError(f"{case} unexpected media streams")


def inspect(path, case):
    h = CASES[case][1]
    fields = "codec_type,codec_name,width,height,pix_fmt,avg_frame_rate,nb_frames,duration,sample_rate,channels"
    streams = json.loads(subprocess.check_output(
        ["ffprobe", "-v", "error", "-show_entries", "stream=" + fields, "-of", "json", str(path)],
        timeout=12))["streams"]
    check_streams(streams, case)
    # Decode the actual encoded row in presentation order. Check every frame, including B-frames.
    stripe = subprocess.check_output([
        "ffmpeg", "-v", "error", "-nostdin", "-threads", "3", "-filter_threads", "1", "-i", str(path),
        "-vf", f"crop=iw:4:0:{int(.35 * h) - 2},scale=240:2:flags=neighbor", "-an", "-pix_fmt", "rgb24",
        "-fps_mode", "passthrough", "-f", "rawvideo", "-",
    ], timeout=120)
    stride = 240 * 2 * 3
    if len(stripe) != FPS * SECONDS * stride:
        raise ValueError("unexpected number of decoded video frames")
    for n in range(FPS * SECONDS):
        offsets = [n * stride + int(x * 240) * 3 for x in CENTERS]
        if marker([stripe[i:i+3] for i in offsets], case) != n:
            raise ValueError(f"{case} bad encoded marker at frame {n}")
    return dict(sha256=perf.digest(path), bytes=path.stat().st_size, verified_markers=FPS * SECONDS, streams=streams)


def fixtures(folder, *, create=False):
    """Publish a complete validated pair. Read-only runs never invoke ffmpeg."""
    if folder.is_symlink() or (folder / "manifest.json").is_symlink():
        raise ValueError("unexpected fixture symlink")
    if not folder.exists() and create:
        folder.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=folder.parent) as tmp:
            output = Path(tmp) / "ready"
            output.mkdir()
            items = {}
            for case in CASES:
                print("Encoding and checking", case, flush=True)
                path = output / f"{case}.mp4"
                encode(path, case)
                items[case] = inspect(path, case)
            (output / "manifest.json").write_text(json.dumps(items, indent=2) + "\n", encoding="utf-8")
            output.rename(folder)
    items = json.loads((folder / "manifest.json").read_text(encoding="utf-8"))
    if set(items) != set(CASES) or set(p.name for p in folder.iterdir()) != {"manifest.json", *(c + ".mp4" for c in CASES)}:
        raise ValueError("unexpected file set")
    for case in CASES:
        path = folder / f"{case}.mp4"
        spec = items[case]
        check_streams(spec["streams"], case)
        if (path.is_symlink() or not path.is_file() or path.stat().st_size != spec["bytes"]
                or spec["verified_markers"] != FPS * SECONDS or perf.digest(path) != spec["sha256"]):
            raise ValueError(f"{case} changed")
    return items
