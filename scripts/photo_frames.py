"""Pixel and timing checks shared by the photo UI and media harnesses."""
import hashlib
from itertools import zip_longest
import json
import math
import os
import re
from pathlib import Path
import sys
import time


def normalized_media_path(path):
    path = os.path.normcase(os.path.normpath(path))
    if sys.platform == "darwin" and os.path.isabs(path):
        return os.path.realpath(path)
    if os.name == "nt":
        if path.startswith("\\\\?\\unc\\"):
            path = "\\\\" + path[8:]
        elif path.startswith("\\\\?\\"):
            path = path[4:]
        # The Windows runner's TEMP can contain an 8.3 alias. Iris opens
        # canonical local paths, while network shares stay lexical.
        if os.path.isabs(path) and not path.startswith("\\\\"):
            return os.path.normcase(os.path.realpath(path))
    return path


def media_matches(iris, path, state, width=None):
    """Check committed identity and dimensions on the renderer that owns this frame."""
    if not isinstance(state.get("media_ready"), bool) or not isinstance(state.get("photo_native"), bool):
        raise RuntimeError("Expected devtools media_ready and photo_native state")
    if not state["media_ready"]:
        return False
    if state["photo_native"]:
        if state["photo_upgrading"] or state["privacy"]:
            return False
        if width is not None and (not state["photo_source_size"] or state["photo_source_size"][0] != width):
            return False
        iris.send(f"photo-path-matches {Path(path).resolve()}")
        prefix = "[iris/control] photo-path-matches "
        return iris.wait_for(prefix)[1] == prefix + "true"
    current = iris.get_prop("path")
    if not current or normalized_media_path(current) != normalized_media_path(path):
        return False
    observed = iris.get_prop("video-params/w")
    return observed is not None and (width is None or observed == str(width))


def interaction(iris):
    iris.send("interaction")
    prefix = "[iris/control] interaction "
    return json.loads(iris.wait_for(prefix)[1][len(prefix):])


def open_media(iris, path, timeout, width=None, *, interval=0.002):
    """Use the generation captured when Iris dispatched this open, even for a repeated path."""
    start = time.perf_counter()
    iris.send(f"open {path}")
    prefix = "[iris/control] open "
    previous = int(iris.wait_for(prefix, timeout=timeout)[1][len(prefix):])
    return wait_for_media(iris, path, start, timeout, width, after=previous, interval=interval)


def wait_for_media(iris, path, start, timeout, width=None, *, after=None, interval=0.002):
    deadline = start + timeout
    while time.perf_counter() < deadline:
        state = interaction(iris)
        committed = after is None or state["committed_generation"] != after
        if committed and media_matches(iris, path, state, width):
            now = time.perf_counter()
            return now - start if start <= now <= deadline else None
        time.sleep(interval)
    return None


def flip_photos(folder, ext):
    # The fixture generator creates exactly 20 different widths in each format.
    photos = [(folder / f"flip-{i:02d}-w{width}.{ext}", width)
              for i, width in enumerate(range(8064, 8024, -2))]
    for path, _ in photos:
        if not path.is_file():
            raise RuntimeError(f"Missing flip fixture {path}")
    return photos


def measure_flip(iris, folder, ext):
    photos = flip_photos(folder, ext)

    def step(direction, target, count=1):
        path, width = target
        start = time.perf_counter()
        for i in range(count):
            if i:
                time.sleep(0.05)
            iris.send(f"key {direction}")
        elapsed = wait_for_media(iris, path, start, 60 if count > 1 else 30, width)
        if elapsed is None:
            raise RuntimeError(f"Timed out waiting for {path} after {count} {direction} press(es)")
        return round(elapsed * 1000)

    first, width = photos[0]
    first_load = iris.open_and_wait(first, timeout=60, width=width)
    if first_load is None:
        raise RuntimeError(f"Could not load first flip fixture {first}")
    time.sleep(0.5)
    iris.mpv_msgs.clear()
    latencies = []
    for photo in photos[1:]:
        latencies.append(step("right", photo))
        time.sleep(0.3)
    step("left", photos[-2])
    burst = step("left", photos[-12], count=10)
    return dict(first_load=first_load, latencies_ms=latencies, burst_10_ms=burst,
                rss=iris.rss_mb(), mpv=list(iris.mpv_msgs)[:20])


def ui_flip_step(iris, path, width, *, keys=("right",), timeout=30):
    """Only probe the UI cache while timing. mpv property reads can stall the UI themselves."""
    start = time.perf_counter()
    deadline = start + timeout

    def reply(command, before):
        prefix = f"[iris/control] {command} "
        remaining = deadline - time.perf_counter()
        if remaining <= 0:
            raise RuntimeError(f"Timed out waiting for the UI to load {path}")
        received, line = iris.wait_for(prefix, remaining)
        if not before <= received <= deadline:
            raise RuntimeError(f"Stale or late {command} reply for {path}")
        return line[len(prefix):], received, received - before

    def probe(command):
        before = time.perf_counter()
        iris.send(command)
        return reply(command, before)

    # A burst must be queued without waiting for each acknowledgement.
    sent = []
    for key in keys:
        if sent:
            time.sleep(0.05)
        sent.append(time.perf_counter())
        iris.send(f"key {key}")
    delays = []
    for key, before in zip(keys, sent, strict=True):
        line, _, elapsed = reply("key", before)
        if line != f"{key} handled=true":
            raise RuntimeError(f"Unhandled or unexpected {key} key before {path}: {line}")
        delays.append(round(elapsed * 1000, 1))
    replies = []
    while True:
        state, _, latency = probe("state")
        replies.append(latency)
        if f" video=({width}, " in state:
            raw_frame, received, latency = probe("interaction")
            replies.append(latency)
            frame = json.loads(raw_frame)
            ready = frame.get("media_ready")
            if not isinstance(ready, bool):
                raise RuntimeError("ui-flip requires a devtools build with media_ready")
            if ready and not (frame["photo_native"] and frame["photo_upgrading"]):
                # Verify the destination independently, after the last timed reply.
                if not media_matches(iris, path, frame, width):
                    raise RuntimeError(f"Expected current photo {path} ({width})")
                result = dict(file=path.name, probes=len(replies), worst_reply_ms=round(max(replies) * 1000, 1),
                              ack_ms=max(delays, default=None),
                              ready_ms=round((received - (sent[-1] if sent else start)) * 1000, 1))
                if len(delays) > 1:
                    result["key_replies_ms"] = delays
                return result
        time.sleep(0.01)


def measure_ui_flip(iris, folder, ext):
    photos = flip_photos(folder, ext)
    first, width = photos[0]
    iris.send(f"open {first}")
    ui_flip_step(iris, first, width, keys=(), timeout=60)
    time.sleep(0.5)
    steps = []
    for path, width in photos[1:]:
        steps.append(ui_flip_step(iris, path, width))
        time.sleep(0.3)
    burst = ui_flip_step(iris, *photos[-11], keys=("left",) * 10, timeout=60)
    return dict(steps=steps, burst=burst)


def video_rect(state_line):
    m = re.search(r"video_rect=Some\((.*?)\) dock=", state_line)
    if not m:
        return None
    nums = [float(x) for x in re.findall(r"-?\d+(?:\.\d+)?", m.group(1))]
    return nums[:4]  # x, y, w, h in window points


def window_width(state_line):
    m = re.search(r"win=\((-?\d+(?:\.\d+)?),", state_line)
    return float(m.group(1)) if m else None


def capture_srgb(path, ui):
    """Compare source colours in sRGB, even on a wide-gamut display."""
    if sys.platform != "darwin":
        return ui["load_image_rgb"](path)  # The Windows capture is an untagged DIB.
    try:
        from PIL import Image, ImageCms
    except ImportError:
        import subprocess
        import tempfile
        with tempfile.TemporaryDirectory(dir=path.parent) as work:
            output = Path(work) / "srgb.png"
            subprocess.run(["/usr/bin/sips", "-m", "/System/Library/ColorSync/Profiles/sRGB Profile.icc",
                            path, "--out", output], capture_output=True, check=True)
            return ui["load_image_rgb"](output)
    import io
    with Image.open(path) as capture:
        image = capture.convert("RGB")
        if profile := capture.info.get("icc_profile"):
            source = ImageCms.getOpenProfile(io.BytesIO(profile))
            image = ImageCms.profileToProfile(image, source, ImageCms.createProfile("sRGB"), outputMode="RGB")
        return ui["ImageBuffer"](width=image.width, height=image.height, rgb=image.tobytes())


def pixel(image, x, y):
    if not (0 <= x < image.width and 0 <= y < image.height):
        raise ValueError(f"Sample {(x, y)} outside {image.width}x{image.height} screenshot")
    start = (int(y) * image.width + int(x)) * 3
    return tuple(image.rgb[start:start + 3])


def quadrants(image, rect, window_width):
    x, y, w, h = rect
    scale = image.width / window_width
    # Stay inside both landscape and portrait fixtures.
    delta = min(w, h) / 6
    return {
        angle: pixel(image, (x + w / 2 + dx * delta) * scale, (y + h / 2 + dy * delta) * scale)
        for angle, dx, dy in [(0, -1, -1), (90, 1, -1), (180, 1, 1), (270, -1, 1)]
    }


# Row-major TL, TR, BL, BR. A single red corner cannot distinguish a
# reflection from a quarter turn. Keep this oracle independent of Iris.
CORNERS = (0, 90, 270, 180)
SWATCHES = {"R": (237, 38, 40), "G": (40, 223, 76), "B": (34, 59, 237), "Y": (237, 214, 40)}
EXIF_LAYOUTS = ("RGBY", "GRYB", "YBGR", "BYRG", "RBGY", "BRYG", "YGBR", "GYRB")


def transform_fixtures(folder):
    from PIL import Image

    image = Image.new("RGB", (1152, 768))
    for index, key in enumerate("RGBY"):
        x, y = index % 2 * 576, index // 2 * 384
        image.paste(SWATCHES[key], (x, y, x + 576, y + 384))
    for ext in ("jpg", "png", "webp", "tiff"):
        for orientation in range(1, 9):
            path = folder / f"o{orientation}.{ext}"
            exif = Image.Exif()
            exif[274] = orientation
            image.save(path, exif=exif, quality=97)
            yield path, orientation


def transform_steps(orientation):
    layout = EXIF_LAYOUTS[orientation - 1]
    rotation = (0, 0, 180, 0, 90, 90, 270, 270)[orientation - 1]
    yield None, layout, rotation
    # Undo each mirrored tag in display space. On 5 and 7 the axes have swapped.
    if orientation == 4:
        layout = layout[2:] + layout[:2]
        yield "shift-h", layout, rotation
    else:
        layout = layout[1] + layout[0] + layout[3] + layout[2]
        yield "h", layout, rotation
    yield "r", layout[2] + layout[0] + layout[3] + layout[1], (rotation + 90) % 360


def layout_matches(colors, layout):
    # Leave room for color conversion, but an orange pixel in the overlap
    # between the red and yellow tolerances cannot prove either orientation.
    for angle, key in zip(CORNERS, layout, strict=True):
        matches = {name for name, rgb in SWATCHES.items() if math.dist(colors[angle], rgb) < 105}
        if matches != {key}:
            return False
    return True


def huge_samples(image, rect, window_width, source_size):
    # video_rect is the viewport, including the black bars. Map the fixture's
    # 500 px cells and 1000 px corner marker into the centered, fitted picture.
    x, y, w, h = rect
    width, height = source_size
    scale = image.width / window_width
    fit = min(w / width, h / height) * scale
    cx, cy = (x + w / 2) * scale, (y + h / 2) * scale

    def sample(u, v):
        return pixel(image, cx + (u - width / 2) * fit, cy + (v - height / 2) * fit)

    gray = [sample(u, v) for u, v in (
        (250, 250), (width - 250, 250), (250, height - 250),
        (width - 1250, height - 250), (width - 250, height - 1250),
        (width / 2 + 250, height / 2 + 250),
    )]
    marker = [sample(width - u, height - v) for u in (250, 750) for v in (250, 750)]
    # Downsampling can move a 4 px orange grid line by a pixel or reduce it
    # to a faint red tint. Look near the expected crossings of each axis.
    offsets = [cell * 500 * fit + dx for cell in (-1, 0, 1) for dx in range(-2, 3)]
    grid = [max(pixel(image, cx + d, cy + 250 * fit)[0] for d in offsets),
            max(pixel(image, cx + 250 * fit, cy + d)[0] for d in offsets)]
    return dict(gray=gray, marker=marker, grid_red=grid)


def huge_matches(samples):
    return (all(25 < min(rgb) and max(rgb) < 100 and max(rgb) - min(rgb) < 35
                for rgb in samples["gray"])
            and all(r > 150 and r - max(g, b) > 80 for r, g, b in samples["marker"])
            and min(samples["grid_red"]) > samples["gray"][-1][0] + 8)


def icc_fixtures(folder, temporary, encode):
    # Different profiles of the same swatch can be visually identical. Always
    # put a contrasting swatch between them to make a stale frame observable.
    groups = {}
    for source in sorted(folder.iterdir()):
        if source.suffix.lower() not in {".png", ".jpg", ".jpeg", ".webp"}:
            continue
        color = source.name.partition("-")[0]
        if color not in {"red", "green", "blue", "orange"}:
            raise RuntimeError(f"Unknown ICC swatch {source}")
        groups.setdefault(color, []).append(source)
    if not groups:
        raise RuntimeError("No ICC fixtures found")
    previous = None
    for row in zip_longest(*sorted(groups.values(), key=len, reverse=True)):
        for source in row:
            if source is None:
                continue
            color = source.name.partition("-")[0]
            if color == previous:
                # A partial fixture set may contain only one hue.
                name, rgb = ("blue", (0, 0, 255)) if color == "red" else ("red", (255, 0, 0))
                guard = temporary / f"{name}-guard.png"
                guard.write_bytes(encode(600, 400, bytes(rgb) * (600 * 400)))
                yield guard
            yield source
            previous = color


def icc_samples(image, rect, window_width):
    x, y, w, h = rect
    scale = image.width / window_width
    colors = quadrants(image, rect, window_width)
    colors["center"] = pixel(image, (x + w / 2) * scale, (y + h / 2) * scale)
    return colors


def icc_matches(colors, name):
    # Broad, disjoint swatch checks only. icc-report.py measures color accuracy
    # against the actual output profile using LittleCMS.
    if colors.keys() != {0, 90, 180, 270, "center"}:
        return False
    color = name.partition("-")[0]
    for r, g, b in colors.values():
        if not {"red": r > 150 and g < 90 and r - max(g, b) > 80,
                "green": g > 150 and g - max(r, b) > 80,
                "blue": b > 150 and b - max(r, g) > 80,
                "orange": r > 140 and g >= 90 and r - g > 25 and g - b > 20}[color]:
            return False
    return True


def icc_hashes(source, snapshot):
    return {"source_sha256": hashlib.sha256(Path(source).read_bytes()).hexdigest(),
            "snap_sha256": hashlib.sha256(Path(snapshot).read_bytes()).hexdigest()}
