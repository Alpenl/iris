#!/usr/bin/env python3
"""Measure photo navigation in disposable Iris windows, or compare two saved captures.

Each run uses two fresh processes. The response pass polls only cached UI state
until ready. The presentation pass samples the window from the last input. Both
require the expected pixels, source path and dimensions before the next action.
Observed times include IPC and sampling. They are not scanout timestamps.
"""

from __future__ import annotations

import argparse
from collections import Counter, defaultdict
from datetime import datetime, timezone
from itertools import permutations
import json
import math
import os
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import sys
import tempfile
import time
import traceback

if __package__:
    from . import performance as perf, photo_frames as frames
else:
    import performance as perf
    import photo_frames as frames

UI = runpy.run_path(str(perf.SCRIPTS / "test-window-interactions.py"))
SCHEMA = "iris.photo-bench/1"
HARNESSES = ("bench_photo.py", "photo_frames.py", "performance.py", "benchmark-plugin-v2.py",
             "test-window-interactions.py", "plugin-ui-harness.py", "control-client.py")
DIRECTIONS = {"L": "left", "R": "right"}
PASSES = ("response", "presentation")
DIRECTORY_SIZES = (20, 8192)
WINDOW_POLICY = "focus-and-pin"
CAPTURES = ("own-window", "own-window-sck", "desktop-rectangle")
WINDOW_STATES = ("visible", "occluded", "shown", "hidden", "minimized", "missing")
DISPLAYABLE = ("visible", "shown")
COUNTERS = ("photo_cache_bytes", "photo_cache_hits", "photo_cache_misses",
            "photo_cancelled", "photo_discarded", "photo_evicted")
STATE_KEYS = ("media_ready", "photo_target_index", "photo_committed_index", "photo_ready_index",
              "photo_stage", "photo_generation", "photo_viewport_scene", "photo_thumbnails", "photo_native",
              "photo_upgrading", "photo_source_size", "photo_output_size", *COUNTERS)
TIMEOUT = 45
PREFIX = "[iris/control] "
CAPTURE_ERRORS = (OSError, ValueError, KeyError, IndexError, TypeError, AttributeError, RuntimeError,
                  ArithmeticError, AssertionError, subprocess.SubprocessError)


def schedule(smoke, directory_size=None):
    """Zero-based targets. The same-sized pair also returns us to the start of the burst."""
    yield "open", "", 0, 0
    if directory_size:
        # Exercise sustained paging before alternating two same-size pictures.
        # Geometry alone cannot distinguish the previous surface from the new one.
        for _ in range(5):
            yield "burst", "R" * 10, 45, 10
            yield "burst", "L" * 10, 45, 0
        for _ in range(20):
            yield "single", "R", 0, 1
            yield "single", "L", 0, 0
        return
    yield "single", "R", 0, 1
    yield "single", "L", 0, 0
    bursts = [(50, "RRR"), (50, "LLL"), (80, "RRL")] if smoke else [
        (50, "R" * 10), (50, "L" * 10), (120, "R" * 7), (120, "L" * 7),
        *((delay, "RRRLLRRRLL") for delay in (50, 50, 80, 80)),
    ]
    target = 0
    for delay, seq in bursts:
        target += seq.count("R") - seq.count("L")
        yield "burst", seq, delay, target


def cards(ext, smoke, directory_size=None):
    w, h, count = (1200, 900, 4) if smoke else (8064, 6048, 20)
    if directory_size is not None:
        if smoke or type(directory_size) is not int or directory_size not in DIRECTORY_SIZES:
            raise ValueError("invalid directory workload")
        w, h = 640, 480
    return [dict(file=f"card-{i:02d}.{ext}", width=w if i < 2 else w - 2 * i,
                 height=h, layout="".join(layout))
            for i, layout in zip(range(count), permutations("RGBY"))]


def encode_card(path, card):
    # Match the noisy 48 MP flip fixtures. Leave texture outside four unambiguous
    # reference patches around the points sampled by photo_frames.quadrants.
    filters = [f"testsrc2=size={card['width']}x{card['height']}", "noise=alls=25:allf=u:all_seed=71"]
    for offset, key in enumerate(card["layout"]):
        x, y = (0.25, 0.55)[offset % 2], (0.23, 0.55)[offset // 2]
        color = bytes(frames.SWATCHES[key]).hex()
        filters.append(f"drawbox=x=iw*{x}:y=ih*{y}:w=iw*0.20:h=ih*0.22:c=0x{color}:t=fill")
    jpeg = path.with_suffix(".jpg")
    if jpeg.exists() or path.exists():
        raise FileExistsError("refusing to replace a fixture")
    subprocess.run(["ffmpeg", "-v", "error", "-nostdin", "-f", "lavfi", "-i", ",".join(filters),
                    "-frames:v", "1", "-q:v", "3", str(jpeg)], timeout=90, check=True)
    if path != jpeg:
        subprocess.run(["sips", "-s", "format", "heic", str(jpeg), "--out", str(path)],
                       stdout=subprocess.DEVNULL, timeout=120, check=True)
        jpeg.unlink()


def album(folder, ext, smoke, *, create=True, directory_size=None):
    """Publish only a complete set. Reuse the exact same encoded bytes across revisions."""
    specs = cards(ext, smoke, directory_size)
    # Only the first 20 paths are viewed. The other names change the listing
    # size without changing decode work, or duplicating hundreds of MB on disk.
    links = {f"photo-{i:05d}.{ext}": specs[i % len(specs)]["file"]
             for i in range(len(specs), directory_size or len(specs))}

    def manifest(directory):
        if {p.name for p in directory.iterdir()} != {c["file"] for c in specs} | links.keys():
            raise ValueError(f"unexpected photo set in {directory}")
        if any((directory / c["file"]).is_symlink() for c in specs):
            raise ValueError("invalid photo fixture link")
        for name, original in links.items():
            path = directory / name
            if path.is_symlink() or not path.samefile(directory / original):
                raise ValueError("changed directory fixture link")
        return [dict(c, sha256=perf.digest(directory / c["file"])) for c in specs]

    if create and not folder.exists():
        if ext == "heic" and sys.platform != "darwin":
            raise ValueError("HEIC generation requires macOS sips. Copy an existing --fixtures-dir from macOS.")
        folder.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=folder.parent) as temp:
            staged = Path(temp) / "staged"
            photos = staged / "photos"
            photos.mkdir(parents=True)
            for card in specs:
                encode_card(photos / card["file"], card)
            for name, original in links.items():
                os.link(photos / original, photos / name)
            (staged / "manifest.json").write_text(json.dumps(manifest(photos), indent=2),
                                                 encoding="utf-8")
            staged.rename(folder)
    stored = json.loads((folder / "manifest.json").read_text(encoding="utf-8"))
    if stored != manifest(folder / "photos"):
        raise ValueError(f"changed photo fixtures in {folder}, use a fresh --fixtures-dir")
    return folder / "photos", stored


def elapsed(start, end=None):
    return round(1000 * ((time.perf_counter() if end is None else end) - start), 3)


def cached(line):
    state = json.loads(line.removeprefix(PREFIX + "interaction "))
    if type(state.get("media_ready")) is not bool:
        raise ValueError("devtools interaction requires a boolean media_ready")
    return {k: state[k] for k in STATE_KEYS if k in state}


def read_reply(session, cmd, start, deadline):
    remaining = deadline - time.perf_counter()
    if remaining <= 0:
        raise TimeoutError("photo observation deadline exceeded")
    when, line = session.wait_for((PREFIX + "key ", PREFIX + "bad keystroke ",
                                   PREFIX + "interaction ", PREFIX + "state "), remaining)
    if not line.startswith(PREFIX + cmd + " ") or not start <= when <= deadline:
        raise ValueError(f"unexpected, late or stale {cmd} reply")
    return when, line


def send_inputs(session, row, path):
    seq = row["seq"]
    if not seq:
        start = time.perf_counter()
        session.send(f"open {path}")
        return start
    # Never wait for a reply between key presses. The session's stderr reader
    # timestamps each reply on arrival even while we continue to issue input.
    sends = []
    index = row["target"] - seq.count("R") + seq.count("L")
    for direction in seq:
        if sends:
            time.sleep(row["interval_ms"] / 1000)
        key = DIRECTIONS[direction]
        index += 1 if direction == "R" else -1
        before = time.perf_counter()
        session.send(f"key {key}")
        probe = time.perf_counter()
        session.send("interaction")
        sends.append((before, probe))
        row["keys"].append(dict(key=key, target=index, sent_ms=elapsed(sends[0][0], before)))
    last = sends[-1][0]
    for event, (before, probe) in zip(row["keys"], sends, strict=True):
        when, line = read_reply(session, "key", before, last + TIMEOUT)
        event.update(ack_ms=elapsed(before, when), handled=line == f"{PREFIX}key {event['key']} handled=true")
        seen, state = read_reply(session, "interaction", probe, last + TIMEOUT)
        event.update(probe_ms=elapsed(probe, seen), observed_ms=elapsed(before, seen), state=cached(state))
    if any(not event["handled"] for event in row["keys"]):
        raise ValueError("unhandled or out-of-order keystroke")
    return last


def decode_snapshot(path):
    # Use the same native decoder on hosts with and without Pillow. The stdlib
    # PNG filter loop can otherwise add seconds between two Retina samples.
    ppm = subprocess.check_output(["ffmpeg", "-nostdin", "-v", "error", "-i", str(path),
                                   "-frames:v", "1", "-f", "image2pipe", "-vcodec", "ppm", "-"],
                                  timeout=10)
    magic, size, peak, pixels = ppm.split(b"\n", 3)
    w, h = map(int, size.split())
    if magic != b"P6" or peak != b"255" or len(pixels) != w * h * 3:
        raise ValueError("invalid screenshot conversion")
    return UI["ui"]["ImageBuffer"](w, h, pixels)


def snapshot(session, row, start, state, card):
    rect, width = frames.video_rect(state), frames.window_width(state)
    if not (rect and len(rect) == 4 and min(rect[2:]) > 0 and width and width > 0):
        return False
    path = session.private_dir / "photo-observation.png"
    path.unlink(missing_ok=True)
    shot = dict(start_ms=elapsed(start), rect=rect, window_width=width)
    row["frames"].append(shot)
    if not session.snap(path):
        raise RuntimeError("could not capture test window")
    shot["finish_ms"] = elapsed(start)
    image = decode_snapshot(path)
    path.unlink()
    colors = frames.quadrants(image, rect, width)
    shot.update(size=[image.width, image.height], rgb=[list(colors[a]) for a in frames.CORNERS])
    return frames.layout_matches(colors, card["layout"])


def window_state(line):
    # Older applications provide geometry without reporting occlusion.
    match = re.search(r"\bvisibility=(\S+)", line)
    if not match:
        return None
    if match[1] not in WINDOW_STATES:
        raise ValueError("unknown photo window state")
    return match[1]


def wait_for_frame(session, row, card, start, mode):
    # Query only the UI caches during the timed interval. Synchronous mpv
    # property reads while decoding a new file can introduce the stall under test.
    deadline = start + TIMEOUT
    while time.perf_counter() < deadline:
        probe = time.perf_counter()
        session.send("interaction")
        received, line = read_reply(session, "interaction", probe, deadline)
        state = cached(line)
        check = dict(at_ms=elapsed(start, received), reply_ms=elapsed(probe, received), state=state)
        row["checks"].append(check)
        probe = time.perf_counter()
        session.send("state")
        observed, line = read_reply(session, "state", probe, deadline)
        size = re.search(r"\bvideo=\((\d+), (\d+)\)", line)
        check.update(geometry_ms=elapsed(start, observed), geometry_reply_ms=elapsed(probe, observed),
                     size=list(map(int, size.groups())) if size else None,
                     renders=int(re.search(r"\brenders=(\d+)", line)[1]))
        visibility = window_state(line)
        if visibility is not None:
            check["visibility"] = visibility
            if visibility not in DISPLAYABLE:
                raise RuntimeError("photo test window lost visibility")
        settled = (target_ready(row, state) and check["size"] == [card["width"], card["height"]]
                   and not state.get("photo_upgrading"))
        if mode == "presentation" or settled:
            check["frame"] = len(row["frames"])
            match = snapshot(session, row, start, line, card)
            if check["frame"] == len(row["frames"]):
                del check["frame"]
            if match and settled and time.perf_counter() <= deadline:
                return
        if "frame" not in check:
            time.sleep(0.01)
    raise TimeoutError("target readiness, dimensions and pixels did not converge")


def target_ready(row, state):
    if state["media_ready"] is not True:
        return False
    for key in ("photo_target_index", "photo_ready_index", "photo_committed_index"):
        observed = state.get(key)
        if observed is None and not state.get("photo_native"):
            continue
        if type(observed) is not int or observed != row["target"]:
            return False
    return True


def path_matches(session, path, state):
    if state.get("photo_native"):
        # The native path never opens mpv. Ask the devtools build to compare
        # its ready identity without writing any private path to the receipt.
        return {"true": True, "false": False}.get(UI["reply"](session, f"photo-path-matches {path}"))
    current = session.get_prop("path")
    return frames.normalized_media_path(current) == frames.normalized_media_path(path) if current else None


def failed_frame_visibility(session):
    """Sample the failing window before any blocking player query, without bringing it to the front."""
    timeout = session.timeout
    try:
        session.timeout = min(timeout, 1.0)
        state = UI["reply"](session, "window-visibility")
        return state if state in WINDOW_STATES else None
    except CAPTURE_ERRORS:
        # Older builds may not expose the window state.
        return None
    finally:
        session.timeout = timeout


def failed_frame_path(session, row, path):
    """One bounded observation after a failed wait, never a successful timing witness."""
    if not row["checks"] or not row["checks"][-1]["state"]["media_ready"]:
        return None
    timeout = session.timeout
    try:
        session.timeout = min(timeout, 1.0)
        return path_matches(session, path, row["checks"][-1]["state"])
    except CAPTURE_ERRORS:
        return None
    finally:
        session.timeout = timeout


def witness(session, row, path, start):
    state = row["checks"][-1]["state"]
    row["path_match"] = path_matches(session, path, state)
    row["path_ms"] = elapsed(start)
    if not row["path_match"]:
        raise ValueError(f"unexpected final path, wanted {path.name}")
    if state.get("photo_native"):
        row["source"], row["output"] = state["photo_source_size"], state["photo_output_size"]
    else:
        row["source"] = [int(session.get_prop("video-params/" + axis)) for axis in ("w", "h")]
        row["output"] = [int(session.get_prop("video-out-params/" + axis)) for axis in ("dw", "dh")]
    row["verified_ms"] = elapsed(start)


def check_output(row, size, native):
    state = row["checks"][-1]["state"]
    if row["path_match"] is not True or row["source"] != size:
        raise ValueError("unverified photo path or dimensions")
    if state.get("photo_native"):
        if not (native and state["photo_upgrading"] is False
                and state["photo_stage"] in ("preview", "fit", "full")
                and row["source"] == state["photo_source_size"] and row["output"] == state["photo_output_size"]):
            raise ValueError("unexpected native photo state")
        w, h = row["output"]
        if not (type(w) is int and type(h) is int and 0 < w <= size[0] and 0 < h <= size[1]
                and abs(size[0] * h - size[1] * w) <= max(size) * 2):
            raise ValueError("invalid native output dimensions")
        if state["photo_stage"] != "full":
            return False
    elif native and not (state.get("photo_native") is False and state.get("photo_stage") == "fallback"):
        raise ValueError("--native requires a build reporting native photos or explicit mpv fallback")
    if row["output"] != size:
        raise ValueError("unexpected full-resolution output dimensions")
    return True


def memory(session):
    try:
        rss, _, _ = perf.JIT["sample_process_metrics"](session.proc)
        return rss or None
    except (OSError, subprocess.SubprocessError):
        return None


def prepare_window(session, sample):
    # On macOS an occluded window can stop receiving display link callbacks.
    # Both passes have independent processes and disposable settings.
    def pinned(line):
        match = re.search(r"\btop=(true|false)\b", line)
        if not match:
            raise ValueError("missing window pin state")
        return match[1] == "true"

    if UI["reply"](session, "focus-window 0") != "0 ok":
        raise RuntimeError("could not focus test window")
    sample["top_before"] = pinned(session.query_ui_line())
    if not sample["top_before"]:
        UI["key"](session, "t")
    sample["window"] = session.resize(*perf.UI_SIZE, settle_s=0)["window"]
    # The pin shortcut raises a toast. Keep that overlay outside the first-open measurement.
    line = UI["wait"](session.query_ui_line, lambda s: "toast=None" in s.split(),
                      "window setup toast to clear", interval=0.1)
    sample["top_at_start"] = pinned(line)
    if not sample["top_at_start"]:
        raise RuntimeError("test window is not pinned")

    def visibility():
        line = UI["reply"](session, "state")
        capture = re.search(r"\bcapture=(\S+)", line)
        if capture:
            if capture[1] not in CAPTURES:
                raise ValueError("unknown snapshot backend")
            sample["capture"] = capture[1]
        sample["visibility_at_start"] = window_state(line)
        return sample["visibility_at_start"]

    # Pinning alone does not prove a window is on the current desktop.
    UI["wait"](visibility, lambda status: status is None or status in DISPLAYABLE,
               "visible photo window", interval=0.1)


def exercise(session, folder, manifest, sample, smoke, native, directory_size=None):
    prepare_window(session, sample)
    sample["baseline_rss_bytes"] = memory(session)
    for kind, seq, interval, target in schedule(smoke, directory_size):
        card = manifest[target]
        path = folder / card["file"]
        row = dict(kind=kind, seq=seq, interval_ms=interval, target=target, file=path.name,
                   keys=[], checks=[], frames=[])
        sample["rows"].append(row)
        start = send_inputs(session, row, path)
        try:
            wait_for_frame(session, row, card, start, sample["pass"])
        except CAPTURE_ERRORS:
            row["visibility_after_failure"] = failed_frame_visibility(session)
            row["path_match_after_failure"] = failed_frame_path(session, row, path)
            raise
        witness(session, row, path, start)
        check_output(row, [card["width"], card["height"]], native)
        row["rss_bytes"] = memory(session)
        if kind == "open":
            count = directory_size or len(manifest)
            line = UI["wait"](session.query_ui_line, lambda s: f" rows={count + 1} " in s,
                              "photo folder scan", timeout=TIMEOUT)
            if directory_size:
                sample["catalog_rows"] = int(re.search(r"\brows=(\d+) ", line)[1])


def measurements(sample, manifest, smoke, native, directory_size=None):
    """Derive metrics from actual replies and frames. Keep failed runs out of comparisons."""
    values = defaultdict(list)
    mode = sample["pass"]
    initial = sample.get("visibility_at_start")
    if initial is not None and initial not in DISPLAYABLE:
        raise ValueError("photo window unavailable before open")
    if directory_size and (type(sample.get("catalog_rows")) is not int
                           or sample["catalog_rows"] != directory_size + 1):
        raise ValueError("missing or incorrect directory row count")
    for row, (kind, seq, delay, target) in zip(sample["rows"], schedule(smoke, directory_size), strict=True):
        card = manifest[target]
        size = [card["width"], card["height"]]
        if (row["kind"], row["seq"], row["interval_ms"], row["target"], row["file"]) != (
                kind, seq, delay, target, card["file"]):
            raise ValueError("wrong photo workload")
        full = check_output(row, size, native)
        replies = []
        index = target - seq.count("R") + seq.count("L")
        sent = None
        for event, direction in zip(row["keys"], seq, strict=True):
            index += 1 if direction == "R" else -1
            if (event["key"] != DIRECTIONS[direction] or event["handled"] is not True
                    or event["target"] != index or not 0 <= event["ack_ms"] <= event["observed_ms"]
                    or (event["sent_ms"] != 0 if sent is None else event["sent_ms"] <= sent)):
                raise ValueError("inconsistent key evidence")
            sent = event["sent_ms"]
            observed = event["state"].get("photo_target_index")
            if observed is not None and (type(observed) is not int or observed != index):
                raise ValueError(f"queued target {observed} differs from expected {index}")
            replies.append(event["probe_ms"])
            if mode == "response":
                values[kind + ".ack_ms"].append(event["ack_ms"])
                values[kind + ".target_ms"].append(event["observed_ms"] if observed is not None else None)
        ready = geometry = settled_at = visible = None
        frame_index = 0
        previous = 0
        for check in row["checks"]:
            if check.get("visibility") != initial:
                raise ValueError("photo window visibility changed during capture")
            if not previous <= check["at_ms"] <= check["geometry_ms"] <= TIMEOUT * 1000:
                raise ValueError("invalid observation order")
            previous = check["geometry_ms"]
            if settled_at is None:
                replies.extend([check["reply_ms"], check["geometry_reply_ms"]])
            at_target = target_ready(row, check["state"])
            # A legacy build may still report the previous file's ready flag.
            identified = check["state"].get("photo_ready_index") is not None or check["size"] == size
            if at_target and identified and ready is None:
                ready = check["at_ms"]
            if at_target and check["size"] == size and geometry is None:
                geometry = check["geometry_ms"]
            settled = at_target and check["size"] == size and not check["state"].get("photo_upgrading")
            if settled and settled_at is None:
                settled_at = check["geometry_ms"]
            if "frame" not in check:
                continue
            if check["frame"] != frame_index or (mode == "response" and not settled):
                raise ValueError("unexpected snapshot in timed response")
            frame = row["frames"][frame_index]
            frame_index += 1
            if not check["geometry_ms"] <= frame["start_ms"] <= frame["finish_ms"] <= TIMEOUT * 1000:
                raise ValueError("inconsistent snapshot timing")
            previous = frame["finish_ms"]
            colors = dict(zip(frames.CORNERS, frame["rgb"], strict=True))
            if frames.layout_matches(colors, card["layout"]):
                if visible is None:
                    visible = frame["finish_ms"]
                    stale = frame_index - 1
            elif visible is not None:
                raise ValueError("stale pixels after a correct frame")
        if (not frame_index or frame_index != len(row["frames"]) or visible is None or not settled
                or row["checks"][-1].get("frame") != frame_index - 1
                or not frame["finish_ms"] <= row["path_ms"] <= row["verified_ms"]):
            raise ValueError("unverified final photo frame")
        if mode == "presentation":
            values[kind + ".visible_upper_ms"].append(visible)
            values[kind + ".frames_before_match"].append(stale)
            values[kind + ".settled_visible_upper_ms"].append(frame["finish_ms"])
            values["snapshot_ms"].extend(s["finish_ms"] - s["start_ms"] for s in row["frames"])
        else:
            values[kind + ".ready_ms"].append(ready)
            values[kind + ".source_geometry_ms"].append(geometry)
            values[kind + ".settled_ms"].append(settled_at)
            values[kind + ".full_geometry_ms"].append(settled_at if full else None)
            values[kind + ".worst_ui_reply_ms"].append(max(replies))
            values["post_rss_bytes"].append(row["rss_bytes"])
    if mode == "response":
        values["baseline_rss_bytes"].append(sample["baseline_rss_bytes"])
        state = sample["rows"][-1]["checks"][-1]["state"]
        for counter in COUNTERS:
            values[counter].append(state.get(counter))
    return values


def summaries(data):
    all_values = defaultdict(list)
    for sample in data["samples"]:
        if "error" in sample:
            continue
        ext = sample["format"]
        observed = measurements(sample, data["fixtures"][ext], data["smoke"], data["native"],
                                data.get("directory_size"))
        for name, values in observed.items():
            all_values[ext + "." + name].extend(values)
    metrics = {}
    for name, values in all_values.items():
        if None in values:
            reason = "process memory unavailable" if name.endswith("rss_bytes") else "not exposed by this build"
            if name.endswith("full_geometry_ms"):
                reason = "preview or fit output, no complete full-resolution sample"
            metrics[name] = {"missing": reason}
            continue
        stats = perf.summarize(values)
        ordered = sorted(values)
        stats.update(p90=ordered[math.ceil(0.90 * len(values)) - 1], maximum=ordered[-1])
        metrics[name] = stats
    return metrics


def cases(data):
    for i in range(data["runs"]):
        for ext in data["formats"]:
            for mode in PASSES:
                yield i + 1, ext, mode


def record_capture(data):
    # Older binaries never reported this field and only supported the original
    # own-window (macOS) or desktop-rectangle (Windows) screenshot path.
    data["capture"] = next((s["capture"] for s in data["samples"] if "capture" in s),
                           "desktop-rectangle" if os.name == "nt" else "own-window")


def verify_capture(data):
    method = data.get("capture")
    if method not in CAPTURES or any(s.get("capture", method) != method for s in data["samples"]):
        raise ValueError("inconsistent snapshot backend")


def capture(args):
    source = perf.commit(args.commit or args.label)
    version = perf.version_at(source)
    if re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", args.label):
        if args.label != f"v{version}" or source != perf.commit(args.label):
            raise perf.IdentityMismatch("version label must name the declared tag commit")
    binary = args.bin.resolve(strict=True)
    ffmpeg = shutil.which("ffmpeg")
    if not ffmpeg:
        raise ValueError("ffmpeg is required for screenshot decoding")
    data = {
        "schema": SCHEMA, "label": args.label, "captured_utc": datetime.now(timezone.utc).isoformat(),
        "host": perf.host(), "binary": perf.binary_identity(binary, "devtools", args.build, source, version),
        "harness": {"commit": perf.commit("HEAD"), "dirty": bool(perf.output("git", "status", "--porcelain")),
                    "sha256": {name: perf.digest(perf.SCRIPTS / name) for name in HARNESSES},
                    "ffmpeg_sha256": perf.digest(Path(ffmpeg))},
        "native": args.native, "smoke": args.smoke, "formats": args.formats, "runs": args.runs,
        "fixtures": {}, "samples": [],
        "window_policy": WINDOW_POLICY,
        "unobserved": {"display_ms": "Window captures cannot measure scanout time.",
                       "full_resolution_present_ms": "Fitted pixels cannot prove native-resolution presentation."},
    }
    group = "smoke" if args.smoke else "full"
    if args.directory_size:
        data["directory_size"] = args.directory_size
        group = f"directory-{args.directory_size}"
    root = (args.fixtures_dir or args.results_dir / "fixtures").resolve() / group
    photos = {}
    for ext in args.formats:
        print(f"Checking {ext} fixtures", flush=True)
        photos[ext], data["fixtures"][ext] = album(root / ext, ext, args.smoke, directory_size=args.directory_size)
    for run, ext, mode in cases(data):
        print(f"{ext} {mode} {run}/{args.runs}", flush=True)
        sample = {"format": ext, "pass": mode, "run": run, "rows": []}
        data["samples"].append(sample)
        try:
            with perf.ui_profile() as profile:
                with UI["IrisHarnessSession"](binary, profile=profile, native_photos=args.native,
                                              timeout=TIMEOUT) as session:
                    exercise(session, photos[ext], data["fixtures"][ext], sample, args.smoke, args.native,
                             args.directory_size)
            measurements(sample, data["fixtures"][ext], args.smoke, args.native, args.directory_size)
        except CAPTURE_ERRORS as error:
            # Never copy stderr or uncontrolled paths to a shareable receipt.
            sample["error"] = f"{type(error).__name__} at step {len(sample['rows'])}"
            traceback.print_exc()
    for ext in args.formats:
        if album(root / ext, ext, args.smoke, create=False,
                 directory_size=args.directory_size)[1] != data["fixtures"][ext]:
            raise perf.IdentityMismatch("photo fixtures changed during capture")
    if perf.digest(binary) != data["binary"]["sha256"]:
        raise perf.IdentityMismatch("binary changed during capture")
    record_capture(data)
    data["metrics"] = summaries(data)
    data["receipt_sha256"] = perf.receipt_digest(data)
    return data


def window_policy(data):
    # Version 1 captures before the pinning change only activated the window.
    return data.get("window_policy", "focus-only")


def verify(data):
    if data["schema"] != SCHEMA or data["receipt_sha256"] != perf.receipt_digest(data):
        raise ValueError("invalid or damaged photo receipt")
    verify_capture(data)
    binary = data["binary"]
    if (not re.fullmatch("[0-9a-f]{40}", binary["source_commit"])
            or not re.fullmatch("[0-9a-f]{64}", binary["sha256"])
            or binary["build"] not in ("debug", "release") or not binary["arch"]
            or not data["host"] or not data["harness"]["sha256"]):
        raise perf.IdentityMismatch("missing or invalid capture identity")
    if (type(data["native"]) is not bool or type(data["smoke"]) is not bool
            or type(data["runs"]) is not int or not 1 <= data["runs"] <= 100
            or not data["formats"] or set(data["formats"]) != set(data["fixtures"])
            or len(data["formats"]) != len(data["fixtures"]) or set(data["formats"]) - {"jpg", "heic"}):
        raise ValueError("unexpected workload")
    for ext, manifest in data["fixtures"].items():
        for card, spec in zip(manifest, cards(ext, data["smoke"], data.get("directory_size")), strict=True):
            if card != dict(spec, sha256=card["sha256"]) or not re.fullmatch("[0-9a-f]{64}", card["sha256"]):
                raise ValueError("invalid photo fixture")
    policy = window_policy(data)
    if policy not in (WINDOW_POLICY, "focus-only"):
        raise ValueError("unknown window policy")
    for sample, expected in zip(data["samples"], cases(data), strict=True):
        if (sample["run"], sample["format"], sample["pass"]) != expected:
            raise ValueError("wrong order of photo runs")
        if policy == WINDOW_POLICY:
            if ("error" not in sample or sample["rows"]) and (
                    type(sample.get("top_before")) is not bool or sample.get("top_at_start") is not True):
                raise ValueError("missing window pin evidence")
        elif "top_before" in sample or "top_at_start" in sample:
            raise ValueError("inconsistent window policy")
    if data["metrics"] != summaries(data):
        raise ValueError("photo summary does not match raw observations")


def failure_details(sample):
    """Summarize the last attempted step, including incomplete legacy observations."""
    if not sample["rows"]:
        return (f"top_at_start={sample.get('top_at_start')}, "
                f"visibility_at_start={sample.get('visibility_at_start')}")
    row = sample["rows"][-1]
    checks = row["checks"]
    last = next((c for c in reversed(checks) if "renders" in c), {})
    ready = next((c for c in checks if c["state"]["media_ready"]), {})
    shots = row["frames"]
    first_size = shots[0].get("size") if shots else None
    last_size = shots[-1].get("size") if shots else None
    path_key = "path_match_after_failure" if "path_match_after_failure" in row else "path_match"
    state = last.get("state", {})
    return (f"generation={state.get('photo_generation')}, viewport_scene={state.get('photo_viewport_scene')}, "
            f"last_window={last.get('visibility')}, "
            f"visibility={row.get('visibility_after_failure')}, {path_key}={row.get(path_key)}, "
            f"video={last.get('size')}, "
            f"renders(first ready → last)={ready.get('renders')} → {last.get('renders')}, "
            f"captures={len(shots)}, size={first_size} → {last_size}")


def failures(data):
    return [f"{s['format']} {s['pass']} #{s['run']} {s['error']} ({failure_details(s)})"
            for s in data["samples"] if "error" in s]


def display(data):
    return [(s["window"], [r["frames"][-1]["size"] for r in s["rows"]]) for s in data["samples"]]


def quality(data):
    """Show differences in delivered detail beside timing deltas for the same inputs."""
    outputs = Counter()
    for sample in data["samples"]:
        if "error" in sample:
            continue
        for row in sample["rows"]:
            state = row["checks"][-1]["state"]
            stage = state["photo_stage"] if state.get("photo_native") else ("fallback" if data["native"] else "mpv")
            source, output = ("×".join(map(str, row[k])) for k in ("source", "output"))
            outputs[f"{sample['format']} {stage} {source} → {output}"] += 1
    return dict(outputs)


def compare(before, after):
    for data in (before, after):
        verify(data)
    a, b = before["binary"], after["binary"]
    if a["source_commit"] != b["source_commit"] and a["sha256"] == b["sha256"]:
        raise perf.IdentityMismatch("same binary attributed to different revisions")
    reason = None
    if failures(before) or failures(after):
        reason = "incomplete capture"
    elif before["host"] != after["host"] or before["capture"] != after["capture"]:
        reason = "different host or capture mechanism"
    elif window_policy(before) != window_policy(after):
        reason = "different window visibility policy"
    elif (a["build"], a["arch"]) != (b["build"], b["arch"]):
        reason = "different build profile or binary architecture"
    elif any(before["harness"][k] != after["harness"][k] for k in ("sha256", "ffmpeg_sha256")):
        reason = "different measurement tools"
    elif any(before.get(k) != after.get(k) for k in ("formats", "runs", "smoke", "directory_size", "fixtures")):
        reason = "different photo workload"
    elif [s.get("visibility_at_start") for s in before["samples"]] != [
            s.get("visibility_at_start") for s in after["samples"]]:
        reason = "different window visibility policy"
    elif display(before) != display(after):
        reason = "different window or screenshot dimensions"
    result = {}
    for key in sorted(before["metrics"].keys() | after["metrics"].keys()):
        old, new = (data["metrics"].get(key, {}) for data in (before, after))
        pair = result[key] = {"before": old, "after": new}
        if reason:
            pair["reason"] = reason
        elif "missing" in old or "missing" in new:
            pair["reason"] = old.get("missing") or new["missing"]
        elif min(old["n"], new["n"]) < 2:
            pair["reason"] = "single observation"
        else:
            pair["delta"] = {stat: new[stat] - old[stat] for stat in ("p50", "p90", "p95", "maximum")}
    return {"before": before["label"], "after": after["label"], "metrics": result,
            "window_policy": [window_policy(before), window_policy(after)],
            "native": [before["native"], after["native"]], "outputs": [quality(before), quality(after)],
            "failures": failures(before) + failures(after), "unobserved": after["unobserved"], "reason": reason}


def markdown(before, after=None):
    def cell(summary):
        if "n" not in summary:
            return summary.get("missing", "—")
        return " / ".join(f"{summary[key]:.4g}" for key in ("p50", "p90", "p95", "maximum")) + f" ({summary['n']})"

    lines = ["# Iris photo performance", ""]
    for data in (before, after) if after else (before,):
        info = data["binary"]
        mode = "smoke" if data["smoke"] else "48 MP"
        if data.get("directory_size"):
            mode = f"640 × 480 directory control, {data['directory_size']} entries"
        backend = "native requested" if data["native"] else "mpv"
        lines.append(f"- **{data['label']}** · {mode} · {backend} · {data['runs']} run(s) · {data['capture']} · "
                     f"{window_policy(data)} · "
                     f"{info['build']} {info['arch']} · declared `{info['source_commit']}` · "
                     f"binary `{info['sha256']}`")
        lines.extend(f"- **FAILED** {e}" for e in failures(data))
        lines.extend(f"  - {size} ({count})" for size, count in quality(data).items())
    lines += ["", "Cells show p50 / p90 / p95 / maximum (n). Times are in ms and memory in bytes.",
              "Open starts at the open command. Flip and burst tails start at the final key. "
              "ACK and target observations are per key.",
              "Output counts cover both passes and show source → decoded pixels. "
              "A fit-sized result can be faster with less detail.",
              "The presentation pass measures visible_upper, settled_visible_upper, frames_before_match and snapshot. "
              "Visible times include capture overhead. Settled means no pending upgrade.",
              "Frames before match counts nonmatching window samples. It cannot count display frames.",
              "Full geometry requires full decoded dimensions. The source geometry alone cannot establish this.",
              "The two passes use separate processes. The filesystem cache is retained. "
              "Both passes require matching path, dimensions and four visible colors.",
              "The window policy describes initial setup. It cannot rule out later occlusion or minimization.",
              "RSS is sampled after each step. Cache counters are sampled after the last step.",
              *before["unobserved"].values(), ""]
    if after:
        result = compare(before, after)
        lines += ["| Metric | Before | After | Δ p50 / p90 / p95 / max |", "| --- | --- | --- | --- |"]
        for key, pair in result["metrics"].items():
            note = pair.get("reason") or " / ".join(f"{v:+.4g}" for v in pair["delta"].values())
            lines.append(f"| {key} | {cell(pair['before'])} | {cell(pair['after'])} | {note} |")
    else:
        lines += ["| Metric | Observed |", "| --- | --- |"]
        for key, summary in sorted(before["metrics"].items()):
            lines.append(f"| {key} | {cell(summary)} |")
    return "\n".join(lines) + "\n"


def formats(value):
    choices = value.split(",")
    if len(set(choices)) != len(choices) or set(choices) - {"jpg", "heic"}:
        raise argparse.ArgumentTypeError("use jpg, heic or jpg,heic")
    return choices


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    bench = commands.add_parser("bench", help="launch fresh devtools windows and observe synthetic photos")
    bench.add_argument("label", type=perf.label, nargs="?", default="HEAD")
    bench.add_argument("--bin", type=Path, help="devtools executable, default target/BUILD/iris[.exe]")
    bench.add_argument("--commit", help="Git revision declared for the executable, defaults to LABEL")
    bench.add_argument("--build", choices=("debug", "release"), default="debug")
    bench.add_argument("--runs", type=int, default=1, help="independent pairs of processes per format")
    bench.add_argument("--formats", type=formats, default="jpg", help="jpg, heic or jpg,heic")
    bench.add_argument("--fixtures-dir", type=Path, help="shared generated media, defaults to RESULTS_DIR/fixtures")
    bench.add_argument("--native", action="store_true", help="request the native backend instead of the explicit mpv baseline and record fallback")
    workload = bench.add_mutually_exclusive_group()
    workload.add_argument("--smoke", action="store_true", help="four smaller cards and a nine-key burst suite")
    workload.add_argument("--directory-size", type=int, choices=DIRECTORY_SIZES,
                          help="compare folder sizes with small cards, rapid input and same-size turns")
    bench.add_argument("--allow-desktop-capture", action="store_true",
                       help="required on Windows where snap captures the on-screen window rectangle")
    cmp = commands.add_parser("compare", help="compare two saved LABEL.json receipts offline")
    cmp.add_argument("base", type=perf.label)
    cmp.add_argument("candidate", type=perf.label)
    cmp.add_argument("--json", action="store_true", help="print JSON instead of Markdown")
    for command in (bench, cmp):
        command.add_argument("--results-dir", type=Path, default=perf.ROOT / "target/performance/photo")
    args = parser.parse_args(argv)
    try:
        if args.command == "compare":
            def load(name):
                data = json.loads((args.results_dir / f"{name}.json").read_text(encoding="utf-8"))
                if data["label"] != name:
                    raise ValueError("photo receipt label mismatch")
                return data

            before, after = load(args.base), load(args.candidate)
            if args.json:
                print(json.dumps(compare(before, after), indent=2, allow_nan=False))
            else:
                print(markdown(before, after), end="")
            return int(bool(failures(before) or failures(after)))
        if not 1 <= args.runs <= 100:
            parser.error("--runs must be 1–100")
        if os.name == "nt" and not args.allow_desktop_capture:
            parser.error("Windows requires --allow-desktop-capture and an unobscured test window")
        if os.name != "nt" and sys.platform != "darwin":
            parser.error("photo capture requires macOS or Windows")
        if args.bin is None:
            args.bin = perf.ROOT / "target" / args.build / ("iris.exe" if os.name == "nt" else "iris")
        args.results_dir.mkdir(parents=True, exist_ok=True)
        raw, report = (args.results_dir / f"{args.label}.{ext}" for ext in ("json", "md"))
        if raw.exists() or report.exists():
            parser.error("capture already exists, use a fresh label or --results-dir")
        data = capture(args)
        verify(data)
        with raw.open("x", encoding="utf-8") as file:
            file.write(json.dumps(data, separators=(",", ":"), allow_nan=False) + "\n")
        with report.open("x", encoding="utf-8") as file:
            file.write(markdown(data))
        print(f"Saved {raw} and {report}")
        return int(bool(failures(data)))
    except (OSError, ValueError, TypeError, KeyError, AttributeError, ArithmeticError,
            RuntimeError, IndexError, subprocess.SubprocessError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    sys.exit(main())
