#!/usr/bin/env python3
"""Capture isolated Iris measurements or compare two saved runs. See docs/PERFORMANCE.md."""

from __future__ import annotations

import argparse
from contextlib import ExitStack, contextmanager
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
import runpy
import statistics
import subprocess
import sys
import tempfile
import time
import traceback

SCRIPTS = Path(__file__).resolve().parent
ROOT = SCRIPTS.parent
JIT = runpy.run_path(str(SCRIPTS / "benchmark-plugin-v2.py"))
PLUGINS = ("iris.guides", "iris.webdav")
PHASES = ("compile_ms", "cache_hit_ms", "instantiate_ms", "callback_ms")
UI_SIZE = (1200, 660)
IMAGE_COUNTS = ("live_images", "peak_images", "retired_images", "dropped_images", "drop_errors")
METRICS = {
    "runtime": ("runtime.wall_ms", "runtime.peak_rss_bytes", "runtime.cpu_sample_ms",
                *(f"{plugin}.{phase}" for plugin in PLUGINS for phase in PHASES)),
    "workload": ("folder.scan_ms", "folder.install_ms", "catalog.search_ms", "catalog.sort_ms",
                 "queue.add_ms", "queue.lookup_all_ms", "queue.move_ms", "queue.save_2k_ms",
                 "queue.save_10k_ms", "queue.reload_10k_ms", "queue.update_10k_ms", "plugin.discovery_ms"),
    **{mode: (f"{mode}.first_ui_ms", f"{mode}.first_interaction_ms", f"{mode}.tab_ms")
       for mode in ("cold", "warm")},
    "video": ("video.open_to_vo_ms", "video.seek_to_vo_ms", "video.abs_avsync_ms", "video.frame_drop_count"),
    "pixels": ("video.open_visible_upper_ms", "video.seek_visible_upper_ms"),
    "photo": ("photo.open_ms", "photo.flip_ms"),
    "render": ("gpui.interval_ms",),
    "cycles": ("window.cycle_ms", "window.post_rss_bytes", "window.post_threads"),
    **{mode: (f"{mode}.pass_ms", *(f"{mode}.{name}" for name in IMAGE_COUNTS))
       for mode in ("timeline", "covers")},
}
UNOBSERVED = {
    "video.first_present_ms": "mpv VO readiness does not identify the first presented frame",
    "video.seek_present_ms": "seek completion does not identify a presented frame",
    "display.interval_ms": "no display presentation timestamps",
    "gpu.texture_bytes": "image lifecycle counters do not measure VRAM",
}


def digest(path):
    sha = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            sha.update(chunk)
    return sha.hexdigest()


def receipt_digest(data):
    body = {k: v for k, v in data.items() if k != "receipt_sha256"}
    return hashlib.sha256(json.dumps(body, sort_keys=True, allow_nan=False).encode()).hexdigest()


def output(*command):
    result = subprocess.run(command, cwd=ROOT, text=True, capture_output=True, check=True, timeout=15)
    return result.stdout.strip()


class IdentityMismatch(ValueError):
    """Mixed artifacts invalidate the capture, including successful probes."""


def commit(revision):
    return output("git", "rev-parse", "--verify", "--end-of-options", f"{revision}^{{commit}}")


def version_at(source):
    manifest = output("git", "show", f"{source}:Cargo.toml")
    match = re.search(r'(?m)^version\s*=\s*"([^"]+)"', manifest.split("[workspace.package]", 1)[-1])
    if not match:
        raise IdentityMismatch("no package version in declared Git revision")
    return match[1]


def binary_identity(path, mode, build, source, version):
    info = {"sha256": digest(path), "size_bytes": path.stat().st_size, "build": build,
            "source_commit": source, "commit_evidence": "declared", "version": version}
    if mode != "workload":
        with tempfile.TemporaryDirectory(prefix="iris-perf-check-") as folder:
            env = profile_env(Path(folder))
            result = subprocess.run([str(path.resolve(strict=True)), "--version"], env=env, check=True,
                                    text=True, capture_output=True, timeout=20)
            if result.stdout.strip() != f"Iris {version}":
                raise IdentityMismatch(f"{mode} --version does not match declared Git revision")
            info["version_evidence"] = "--version"
            if mode == "devtools":
                receipt = JIT["measure"](path.resolve(), env=env)["receipt"]
                if receipt["debug"] is not (build == "debug"):
                    raise IdentityMismatch("--devtools-build does not match devtools runtime receipt")
                info["arch"] = receipt["arch"]
                info["build_evidence"] = "--check-plugin-runtime"
    return info


def host():
    result = {"system": platform.platform(), "arch": platform.machine(),
              "cpu": platform.processor(), "logical_cpus": os.cpu_count(), "python": platform.python_version()}
    if sys.platform == "darwin":
        for key in ("hw.model", "hw.memsize", "machdep.cpu.brand_string"):
            result[key] = output("sysctl", "-n", key)
    elif os.name == "nt":
        result["cpu"] = os.environ.get("PROCESSOR_IDENTIFIER", result["cpu"])
    return result


def profile_env(folder):
    env = {k: v for k, v in os.environ.items() if not k.startswith("IRIS_")}
    for var, name in (("SETTINGS", "settings.conf"), ("LOG_DIR", "logs"),
                      ("TEST_VAULT", "vault.json"), ("PLUGINS_V2", "plugins-v2")):
        env["IRIS_" + var] = str(folder / name)
    env.update(TMPDIR=str(folder), TMP=str(folder), TEMP=str(folder))
    return env


def summarize(values, *, intervals=False):
    if not values or any(type(v) not in (int, float) or not math.isfinite(v) or v < 0 for v in values):
        raise ValueError("expected non-negative finite observations")
    ordered = sorted(values)
    result = {"n": len(values), "p50": statistics.median(ordered),
              "p95": ordered[math.ceil(0.95 * len(values)) - 1]}
    if intervals:
        # Count observed intervals over each budget, never inferred dropped frames.
        result["over_budget"] = {f"{hz}Hz": sum(v * hz > 1000 for v in values) for hz in (60, 120)}
    return result


def metrics(data):
    result = {name: {"status": "missing", "reason": why} for name, why in UNOBSERVED.items()}
    for scope, names in METRICS.items():
        rows = data["samples"].get(scope, [])
        expected = 1 if scope in ("cycles", "timeline", "covers") else data["runs"]
        for name in names:
            values = []
            complete = 0
            for row in rows:
                item = row["values"].get(name)
                if item is not None and item != []:
                    values.extend(item if isinstance(item, list) else [item])
                    complete += 1
            if not values:
                result[name] = {"status": "missing", "reason": data["missing"].get(
                    name, data["missing"].get(scope, "no observations"))}
            else:
                result[name] = summarize(values, intervals=name == "gpui.interval_ms")
                if complete != expected or scope in data["errors"]:
                    result[name].update(status="partial", reason="incomplete probe, see samples and errors")
                else:
                    result[name]["status"] = "ok"
    return result


@contextmanager
def observation(data, scope):
    row = {"offset_ns": time.perf_counter_ns() - data["origin_ns"], "values": {}}
    data["samples"].setdefault(scope, []).append(row)
    try:
        yield row
        for value in row["values"].values():
            if value is not None and value != []:
                summarize(value if isinstance(value, list) else [value])
    except IdentityMismatch:
        raise
    except (OSError, ValueError, TypeError, KeyError, AssertionError, RuntimeError, TimeoutError,
            subprocess.SubprocessError) as exc:
        # Do not copy arbitrary stderr, paths, environment values or UI state into receipts.
        frames = [f for f in traceback.extract_tb(exc.__traceback__) if Path(f.filename).parent == SCRIPTS]
        stage = f"{frames[-1].name} line {frames[-1].lineno}" if frames else scope
        if isinstance(exc, AssertionError) and str(exc).startswith("waiting for "):
            stage = str(exc).split(", last observation", 1)[0]
        elif isinstance(exc, subprocess.CalledProcessError):
            stage = f"child exited {exc.returncode}"
        row["error"] = f"{type(exc).__name__} in {stage}"
        row["values"] = {}
        data["errors"].setdefault(scope, []).append(row["error"])
        data["missing"][scope] = f"probe failed ({row['error']})"
        print(f"{scope} probe failed ({row['error']})", file=sys.stderr, flush=True)


def fixture(data, scope, identity):
    if data["fixtures"].setdefault(scope, identity) != identity:
        raise IdentityMismatch(f"{scope} fixture changed between samples")


def runtime(data, row, binary, env):
    probe = JIT["measure"](binary, env=env)
    receipt = probe["receipt"]
    if receipt["debug"] is not (data["binaries"]["runtime"]["build"] == "debug"):
        raise IdentityMismatch("--build does not match runtime receipt")
    data["binaries"]["runtime"].update(arch=receipt["arch"], build_evidence="--check-plugin-runtime")
    plugins = {plugin["plugin"]: plugin for plugin in receipt["plugins"]}
    if len(receipt["plugins"]) != len(PLUGINS) or set(plugins) != set(PLUGINS):
        raise ValueError("unexpected embedded plugins")
    identity = {k: receipt[k] for k in ("os", "arch", "protocol", "abi", "api_version", "engine")}
    for name in PLUGINS:
        plugin = plugins[name]
        if not re.fullmatch("[0-9a-f]{64}", plugin["content_sha256"]) or plugin["wasm_bytes"] <= 0:
            raise ValueError("missing embedded plugin identity")
        identity[name] = {k: plugin[k] for k in ("content_sha256", "wasm_bytes")}
        row["values"].update({f"{name}.{phase}": plugin[phase] for phase in PHASES})
    fixture(data, "runtime", identity)
    cpu = probe.get("cpu_seconds_sampled")
    row["values"].update({"runtime.wall_ms": probe["wall_ms"],
                          "runtime.cpu_sample_ms": None if cpu is None else cpu * 1000,
                          "runtime.peak_rss_bytes": probe["peak_rss_bytes"] or None})


def workload(data, row, binary, env):
    result = subprocess.run([str(binary)], env=env, text=True, capture_output=True, check=True, timeout=180)
    probe = json.loads(result.stdout)
    binary_info = data["binaries"]["workload"]
    if probe["commit"] != data["source_commit"] or probe["version"] != binary_info["version"]:
        raise IdentityMismatch("workload IRIS_BENCH_COMMIT or version does not match capture")
    if probe["debug"] is not (binary_info["build"] == "debug"):
        raise IdentityMismatch("--workload-build does not match workload receipt")
    if probe["source_sha256"] != digest(ROOT / "crates/iris-app/examples/performance.rs"):
        raise IdentityMismatch("workload example source mismatch")
    if probe["added"] != 10000 or probe["persisted"] not in (2000, 10000):
        raise ValueError("unexpected benchmark result")
    binary_info.update(commit_evidence="embedded IRIS_BENCH_COMMIT", version_evidence="CARGO_PKG_VERSION",
                       build_evidence="debug_assertions")
    fixture(data, "workload", {k: probe[k] for k in ("fixture", "source_sha256")})
    row["values"] = {k: probe["samples"][k] for k in METRICS["workload"]}
    row.update({k: probe[k] for k in ("commit", "version", "added", "persisted", "partial_save_ms")})
    if probe["persisted"] != 10000:
        for name in METRICS["workload"]:
            if name.endswith("_10k_ms"):
                row["values"][name] = None
                data["missing"][name] = f"only {probe['persisted']}/10000 persisted"
    if probe["discovery_error"]:
        data["errors"].setdefault("discovery", []).append("discovery failed")
        data["missing"]["plugin.discovery_ms"] = "embedded plugin discovery failed"


def movie_fixture(path, *, preview=False):
    path.parent.mkdir()
    inputs = ["-f", "lavfi", "-i"]
    video = "testsrc2=size=256x144:rate=4:duration=100" if preview else "testsrc2=size=640x360:rate=30:duration=12"
    audio = ["-an"] if preview else [*inputs, "anullsrc=r=48000:cl=stereo:d=12", "-c:a", "aac"]
    subprocess.run(["ffmpeg", "-v", "error", "-nostdin", *inputs, video, *audio, "-c:v", "libx264",
                    "-threads", "1", "-preset", "veryfast", "-pix_fmt", "yuv420p",
                    "-g", "4" if preview else "30", "-sc_threshold", "0", str(path)],
                   check=True, capture_output=True, timeout=60)
    fields = "codec_type,codec_name,width,height,avg_frame_rate,nb_frames,duration,sample_rate,channels"
    info = output("ffprobe", "-v", "error", "-show_entries", "stream=" + fields, "-of", "json", str(path))
    streams = json.loads(info)["streams"]
    verify_streams(streams, preview)
    return {"sha256": digest(path), "streams": streams}


def verify_streams(streams, preview=False):
    seconds, width, height, fps = (100, 256, 144, 4) if preview else (12, 640, 360, 30)
    video = {"codec_type": "video", "codec_name": "h264", "width": width, "height": height,
             "avg_frame_rate": f"{fps}/1", "nb_frames": str(fps * seconds)}
    audio = {"codec_type": "audio", "codec_name": "aac", "sample_rate": "48000", "channels": 2}
    expected = [video] if preview else [video, audio]
    if len(streams) != len(expected):
        raise ValueError("unexpected stream count")
    for stream, required in zip(streams, expected):
        if not required.items() <= stream.items() or not math.isclose(float(stream["duration"]), seconds, abs_tol=0.025):
            raise ValueError("unexpected media fixture")


@contextmanager
def ui_profile():
    profile = tempfile.TemporaryDirectory(prefix="iris-perf-ui-")
    with profile as folder:
        # Request the workload size before the first render. The desktop can
        # constrain a default-sized window differently on successive launches.
        width, height = UI_SIZE
        (Path(folder) / "settings.conf").write_text(
            f"auto_update = off\nwindow_width = {width}\nwindow_height = {height}\n",
            encoding="utf-8",
        )
        yield profile


def ui_workloads(data, ui, session, movie, photos, *, key_events):
    with observation(data, "render") as render:
        ui["reply"](session, "focus-window 0")
        size = session.resize(*UI_SIZE)["window"]
        supported = key_events and ui["start_render_probe"](session)
        if movie is not None:
            with observation(data, "video") as row:
                ui["perf_video"](session, movie, row)
                fixture(data, "video_output", {k: row["output"][k] for k in ("current-vo", "current-ao", "hwdec-current")})
        with observation(data, "photo") as row:
            ui["perf_photos"](session, photos, row, key_events=key_events)
        if not key_events:
            return
        if supported and movie and "video" not in data["errors"] and "photo" not in data["errors"]:
            fixture(data, "render", {"window": size, "video": data["fixtures"].get("video"),
                                     "photos": data["fixtures"]["photo"]})
            state = ui["perf_snapshot"](session)
            render["values"]["gpui.interval_ms"] = [v / 1000 for v in state["render_intervals_us"]]
            render["images"] = {k: state[k] for k in IMAGE_COUNTS}
        else:
            data["missing"]["render"] = ("incomplete interaction sequence" if supported
                                          else "devtools does not implement perf-start")


def preview(data, ui, session, folder, scope, count, row):
    movie = folder / "clip-000.mp4"
    identity = movie_fixture(movie, preview=True)
    if scope == "covers":
        for index in range(1, ui["COVERS"]):
            os.link(movie, folder / f"clip-{index:03}.mp4")
    session.open_and_wait(movie)
    ui["check"](session.pause_playback(), "pause failed")
    ui["wait"](lambda: session.get_prop("pause"), lambda p: p == "yes", "initial pause")
    ui["reply"](session, "focus-window 0")
    ui["key"](session, "t")
    size = session.resize(*UI_SIZE)["window"]
    fixture(data, scope, {"movie": identity, "passes": count, "window": size})
    try:
        ui["interaction"](session)
    except RuntimeError as exc:
        if "unknown command: interaction" not in str(exc):
            raise
        data["missing"][scope] = "requires devtools interaction snapshots"
        return
    supported = ui["start_render_probe"](session)
    sweep = ui["sweep"] if scope == "timeline" else ui["sweep_covers"]
    row["passes"] = sweep(session, count)
    row["values"][f"{scope}.pass_ms"] = [p["elapsed_ms"] for p in row["passes"] if p["phase"] == "eviction"]
    if supported:
        state = ui["perf_snapshot"](session)
        row["values"].update({f"{scope}.{k}": state[k] for k in IMAGE_COUNTS})
    else:
        data["missing"][scope] = "devtools does not implement perf-start"


def color_fixture(movie):
    # A seek across the color boundary is visible even when the control
    # channel reports the new playback position before updating the surface.
    subprocess.run([
        "ffmpeg", "-v", "error", "-nostdin",
        "-f", "lavfi", "-i", "color=c=red:s=320x180:d=10:r=24",
        "-f", "lavfi", "-i", "color=c=blue:s=320x180:d=6:r=24",
        "-filter_complex", "[0:v][1:v]concat=n=2:v=1:a=0[v]", "-map", "[v]",
        "-an", "-c:v", "libx264", "-threads", "1", "-g", "24", "-sc_threshold", "0",
        "-pix_fmt", "yuv420p", str(movie),
    ], check=True, capture_output=True, timeout=60)
    return digest(movie)


def frame_color(rgb):
    red, green, blue = rgb
    if red > 170 and max(green, blue) < 95:
        return "red"
    if blue > 170 and max(red, green) < 95:
        return "blue"
    return None


def visible_frames(session, movie, row):
    # macOS snap captures just the test window. Never use Windows' desktop
    # rectangle for unattended captures and never retain snapshots in receipts.
    snap = movie.with_suffix(".png")

    def sample():
        if not session.snap(snap):
            raise RuntimeError("window capture unavailable")
        end = time.perf_counter_ns()
        pixel = subprocess.check_output([
            "ffmpeg", "-v", "error", "-nostdin", "-i", str(snap), "-vf", "crop=8:8,scale=1:1",
            "-frames:v", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "-",
        ], timeout=10, stderr=subprocess.PIPE)
        return frame_color(pixel), end

    if sample()[0] == "red":
        raise ValueError("ambiguous starting frame")
    for action, command, color in (("open", f"open {movie}", "red"), ("seek", "mpv seek 12 absolute+exact", "blue")):
        start = time.perf_counter_ns()
        session.send(command)
        count = 0
        while True:
            observed, end = sample()
            count += 1
            if end - start >= 8_000_000_000:
                raise TimeoutError(f"{action} color transition not observed")
            if observed == color:
                break
        if Path(session.get_prop("path") or "").resolve() != movie.resolve():
            raise ValueError("unexpected active video")
        row[action] = {"elapsed_ns": end - start, "snapshots": count, "color": observed}
        row["values"][f"video.{action}_visible_upper_ms"] = (end - start) / 1e6


def capture_ui(data, args):
    ui = runpy.run_path(str(SCRIPTS / "test-window-interactions.py"))
    key_events = not args.no_key_events
    data["fixtures"]["key_events"] = key_events
    if not key_events:
        for metric in ("cold.first_interaction_ms", "cold.tab_ms", "warm.first_interaction_ms",
                       "warm.tab_ms", "photo.flip_ms", "render", "cycles", "timeline", "covers"):
            data["missing"][metric] = "disabled by --no-key-events"
    binary = args.devtools_bin.resolve(strict=True)
    session_type = ui["IrisHarnessSession"]
    with tempfile.TemporaryDirectory(prefix="iris-perf-media-") as folder:
        root = Path(folder)
        movie = root / "video" / "sample.mp4"
        try:
            fixture(data, "video", movie_fixture(movie))
        except (OSError, ValueError, KeyError, subprocess.SubprocessError):
            data["errors"]["fixture"] = ["ffmpeg H.264/AAC fixture failed"]
            data["missing"]["video"] = data["missing"]["cycles"] = "requires verified ffmpeg/ffprobe H.264 and AAC fixture"
            movie = None
        write_png = ui["ui"]["write_synthetic_test_png"]
        photos = [(write_png(root / "photos" / f"card-{i}.png", width, 1080), width)
                  for i, width in enumerate([1920, 2048] * 4)]
        fixture(data, "photo", [digest(path) for path, _ in photos])
        if not args.visible_frames:
            data["missing"]["pixels"] = "requires --visible-frames on macOS"
        patch = root / "colors.mp4"
        for index in range(args.runs):
            print(f"UI {index + 1}/{args.runs}", flush=True)
            with ui_profile() as profile:
                for mode in ("cold", "warm"):
                    with ExitStack() as stack:
                        with observation(data, mode) as row:
                            session = stack.enter_context(session_type(binary, profile=profile))
                            ui["perf_startup"](session, mode, row, key_events=key_events)
                            fixture(data, mode, {"window": row["window"], "sidebar": row["sidebar"]})
                        if "error" in row:
                            data["missing"]["warm"] = "incomplete startup pair"
                            break
                        if mode == "warm":
                            ui_workloads(data, ui, session, movie, photos, key_events=key_events)
                            if args.visible_frames:
                                with observation(data, "pixels") as row:
                                    sha = digest(patch) if patch.exists() else color_fixture(patch)
                                    fixture(data, "pixels", {"sha256": sha, "window": session.query_ui_json()["window"]})
                                    visible_frames(session, patch, row)
        if not key_events:
            return
        if sys.platform != "darwin" or not args.cycles:
            data["missing"]["cycles"] = "requires macOS and --cycles > 0"
        elif movie:
            with observation(data, "cycles") as row, ui_profile() as profile, session_type(binary, profile=profile) as session:
                fixture(data, "cycles", {"video": data["fixtures"]["video"], "cycles": args.cycles})
                ui["perf_cycles"](session, movie, args.cycles, JIT["sample_process_metrics"], row)
        for scope, count, flag in (("timeline", args.sweep, "--sweep"), ("covers", args.covers, "--covers")):
            if count:
                print(f"{scope} {count} passes", flush=True)
                with observation(data, scope) as row, ui_profile() as profile, session_type(binary, profile=profile) as session:
                    preview(data, ui, session, root / scope, scope, count, row)
            else:
                data["missing"][scope] = f"requires {flag} N"


def capture(args):
    paths = {"runtime": (args.bin, args.build), "workload": (args.workload_bin, args.workload_build),
             "devtools": (args.devtools_bin, args.devtools_build)}
    source = commit(args.commit or args.label)
    version = version_at(source)
    if re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", args.label):
        if args.label != f"v{version}" or source != commit(args.label):
            raise IdentityMismatch("version label must name the declared tag commit")
    if args.devtools_bin and commit(args.devtools_commit) != source:
        raise IdentityMismatch("mixed runtime and devtools source commits")
    data = {
        "schema": 1, "label": args.label, "source_commit": source,
        "captured_utc": datetime.now(timezone.utc).isoformat(), "host": host(),
        "harness": {"commit": output("git", "rev-parse", "HEAD"),
                    "dirty": bool(output("git", "status", "--porcelain")),
                    "sha256": {name: digest(SCRIPTS / name) for name in (
                        "performance.py", "benchmark-plugin-v2.py", "test-window-interactions.py",
                        "plugin-ui-harness.py", "control-client.py")}},
        "binaries": {mode: binary_identity(path, mode, build, source, version)
                     for mode, (path, build) in paths.items() if path is not None},
        "origin_ns": time.perf_counter_ns(), "runs": args.runs, "fixtures": {},
        "samples": {}, "errors": {}, "missing": {},
    }
    for scope, run in (("runtime", runtime), ("workload", workload)):
        binary = paths[scope][0]
        if binary is None:
            data["missing"][scope] = "requires --workload-bin"
            continue
        for index in range(args.runs):
            print(f"{scope} {index + 1}/{args.runs}", flush=True)
            with observation(data, scope) as row, tempfile.TemporaryDirectory(prefix="iris-perf-") as folder:
                run(data, row, binary.resolve(strict=True), profile_env(Path(folder)))
    if args.devtools_bin:
        capture_ui(data, args)
    else:
        for scope in METRICS.keys() - {"runtime", "workload"}:
            data["missing"][scope] = "requires --devtools-bin"
    for mode, (path, _) in paths.items():
        if path and digest(path) != data["binaries"][mode]["sha256"]:
            raise IdentityMismatch(f"{mode} binary changed during capture")
    data["metrics"] = metrics(data)
    data["receipt_sha256"] = receipt_digest(data)
    return data


def verify(data):
    # A checksum catches accidental edits. Independently validate provenance and
    # recompute aggregates so rehashing stale summaries cannot make them valid.
    if data["schema"] != 1 or data["receipt_sha256"] != receipt_digest(data):
        raise ValueError("unsupported or damaged performance receipt")
    source = data["source_commit"]
    version = data["binaries"]["runtime"]["version"]
    if not re.fullmatch("[0-9a-f]{40}", source) or not data["host"] or not data["harness"]["sha256"]:
        raise ValueError("missing identity")
    if re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", data["label"]) and data["label"] != f"v{version}":
        raise IdentityMismatch("version label mismatch")
    for binary in data["binaries"].values():
        if (binary["source_commit"] != source or binary["version"] != version
                or binary["build"] not in ("release", "debug") or not re.fullmatch("[0-9a-f]{64}", binary["sha256"])):
            raise IdentityMismatch("mixed or invalid binary identities")
    if not 1 <= data["runs"] <= 100 or len(data["samples"]["runtime"]) != data["runs"]:
        raise ValueError("invalid sample count")
    for scope, rows in data["samples"].items():
        binary = scope if scope in ("runtime", "workload") else "devtools"
        if binary not in data["binaries"] or scope not in METRICS:
            raise ValueError("unknown sample source")
        last = -1
        for row in rows:
            values = row["values"]
            if row["offset_ns"] <= last or set(values) - set(METRICS[scope]):
                raise ValueError("invalid sample order or metric")
            last = row["offset_ns"]
            if not values:
                if scope not in data["missing"]:
                    raise ValueError("unexplained empty sample")
                continue
            if not data["fixtures"].get(scope):
                raise ValueError("missing fixture")
            if scope == "workload":
                if row["commit"] != source or row["version"] != version or row["added"] != 10000:
                    raise IdentityMismatch("mixed workload samples")
                if any((values[k] is not None) != (row["persisted"] == 10000) for k in values if k.endswith("_10k_ms")):
                    raise ValueError("queue retention mismatch")
            if scope == "video":
                verify_streams(data["fixtures"]["video"]["streams"])
                if "video.abs_avsync_ms" in values and values["video.abs_avsync_ms"] != [abs(s["offset_ms"]) for s in row["avsync"]]:
                    raise ValueError("inconsistent A/V observations")
            if scope == "pixels":
                for action, color in (("open", "red"), ("seek", "blue")):
                    transition = row[action]
                    if (transition["color"] != color or transition["snapshots"] < 1
                            or not 0 < transition["elapsed_ns"] < 8_000_000_000
                            or values[f"video.{action}_visible_upper_ms"] != transition["elapsed_ns"] / 1e6):
                        raise ValueError("invalid window color transition")
            if scope == "render" and len(values["gpui.interval_ms"]) != 180:
                raise ValueError("incomplete render trace")
    computed = metrics(data)
    if data["metrics"] != computed:
        raise ValueError("saved summary does not match raw samples")
    return computed


def compare(before, after):
    summaries = [verify(run) for run in (before, after)]
    for mode in before["binaries"].keys() & after["binaries"].keys():
        if (before["source_commit"] != after["source_commit"]
                and before["binaries"][mode]["sha256"] == after["binaries"][mode]["sha256"]):
            raise IdentityMismatch(f"same {mode} binary attributed to different commits")
    result = {}
    for scope, names in {**METRICS, "unobserved": tuple(UNOBSERVED)}.items():
        binary = scope if scope in ("runtime", "workload") else "devtools"
        for name in names:
            old, new = (summary[name] for summary in summaries)
            entry = result[name] = {"before": old, "after": new}
            if old["status"] != "ok" or new["status"] != "ok":
                entry["reason"] = " / ".join(dict.fromkeys(x["reason"] for x in (old, new) if "reason" in x))
            elif before["host"] != after["host"]:
                entry["reason"] = "different host or Python"
            elif before["binaries"][binary]["build"] != after["binaries"][binary]["build"]:
                entry["reason"] = "different build profile"
            elif before["binaries"][binary].get("arch") != after["binaries"][binary].get("arch"):
                entry["reason"] = "different binary architecture"
            elif before["harness"]["sha256"] != after["harness"]["sha256"]:
                entry["reason"] = "different harness"
            elif binary == "devtools" and before["fixtures"].get("key_events") != after["fixtures"].get("key_events"):
                entry["reason"] = "different keyboard input mode"
            elif before["fixtures"].get(scope) != after["fixtures"].get(scope):
                entry["reason"] = "different fixture"
            elif scope in ("video", "render") and before["fixtures"].get("video_output") != after["fixtures"].get("video_output"):
                entry["reason"] = "different playback output"
            elif name == "plugin.discovery_ms" and before["fixtures"].get("runtime") != after["fixtures"].get("runtime"):
                entry["reason"] = "different embedded plugins"
            elif min(old["n"], new["n"]) < 2:
                entry["reason"] = "single observation"
            else:
                entry["delta"] = {p: new[p] - old[p] for p in ("p50", "p95")}
    return result


def render_comparison(before, after):
    def cell(m):
        return f"{m['p50']:.4g}/{m['p95']:.4g} n={m['n']}" if "p50" in m else "—"

    print(f"{'p50/p95':<34} {before['label']:<24} {after['label']:<24} change (after − before)")
    for name, pair in compare(before, after).items():
        delta = pair.get("delta")
        note = f"{delta['p50']:+.4g}/{delta['p95']:+.4g}" if delta else pair["reason"]
        print(f"{name:<34} {cell(pair['before']):<24} {cell(pair['after']):<24} {note}")
        if name == "gpui.interval_ms":
            for side in ("before", "after"):
                if "over_budget" in pair[side]:
                    counts = pair[side]["over_budget"]
                    print(f"  {side} intervals over 60/120 Hz budgets: {counts['60Hz']}/{counts['120Hz']}")


def label(value):
    if not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9._-]{0,95}", value):
        raise argparse.ArgumentTypeError("use a short local label, without a path")
    return value


def load(path, name):
    data = json.loads((path / f"{name}.json").read_text(encoding="utf-8"))
    if data["schema"] != 1 or data["label"] != name or not data["samples"].get("runtime"):
        raise ValueError(f"invalid or unsupported capture {name}")
    return data


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    cap = sub.add_parser("capture", help="measure supplied local binaries in disposable profiles")
    cap.add_argument("label", type=label)
    cap.add_argument("--commit", help="local Git revision for the supplied binaries, defaults to LABEL")
    cap.add_argument("--bin", required=True, type=Path, help="Iris executable for --version and --check-plugin-runtime")
    cap.add_argument("--workload-bin", type=Path, help="iris-app performance example for the same source")
    cap.add_argument("--devtools-bin", type=Path, help="opt in to launching a separate GUI devtools build")
    cap.add_argument("--devtools-commit", help="required source revision for --devtools-bin")
    for flag in ("--build", "--workload-build", "--devtools-build"):
        cap.add_argument(flag, choices=("release", "debug"), default="release")
    cap.add_argument("--runs", type=int, default=5)
    cap.add_argument("--cycles", type=int, help="macOS new-window/open/close cycles (default 5)")
    cap.add_argument("--no-key-events", action="store_true",
                     help="omit keyboard-driven probes on older devtools builds")
    cap.add_argument("--visible-frames", action="store_true",
                     help="observe color changes in disposable macOS test window snapshots")
    cap.add_argument("--sweep", type=int, default=0, help="oversubscribed timeline passes")
    cap.add_argument("--covers", type=int, default=0, help="oversubscribed directory passes")
    cmp = sub.add_parser("compare", help="read two existing JSON captures without launching Iris")
    cmp.add_argument("before", type=label)
    cmp.add_argument("after", type=label)
    cmp.add_argument("--json", action="store_true")
    for command in (cap, cmp):
        command.add_argument("--results-dir", type=Path, default=ROOT / "target" / "performance")
    args = parser.parse_args(argv)
    try:
        if args.command == "compare":
            before, after = (load(args.results_dir, name) for name in (args.before, args.after))
            if args.json:
                print(json.dumps(compare(before, after), indent=2, allow_nan=False))
            else:
                render_comparison(before, after)
            return 0
        if args.no_key_events and (not args.devtools_bin or args.cycles or args.sweep or args.covers):
            parser.error("--no-key-events requires --devtools-bin and excludes cycles, sweeps and covers")
        if args.cycles is None:
            args.cycles = 0 if args.no_key_events else 5
        if not 1 <= args.runs <= 100 or not all(0 <= n <= 100 for n in (args.cycles, args.sweep, args.covers)):
            parser.error("runs must be 1–100 and pass counts 0–100")
        if bool(args.devtools_bin) != bool(args.devtools_commit):
            parser.error("--devtools-bin and --devtools-commit must be supplied together")
        if args.visible_frames and (not args.devtools_bin or sys.platform != "darwin"):
            parser.error("--visible-frames requires a macOS devtools build")
        if (args.sweep or args.covers) and not args.devtools_bin:
            parser.error("--sweep and --covers require --devtools-bin")
        args.results_dir.mkdir(parents=True, exist_ok=True)
        path = args.results_dir / f"{args.label}.json"
        if path.exists():
            parser.error(f"{path} already exists, use a fresh label or --results-dir")
        data = capture(args)
        verify(data)
        text = json.dumps(data, allow_nan=False, indent=2) + "\n"
        with path.open("x", encoding="utf-8") as file:
            file.write(text)
        print(f"Saved {path}", flush=True)
        return 1 if data["errors"] else 0
    except (OSError, ValueError, TypeError, KeyError, AttributeError, OverflowError, subprocess.SubprocessError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    raise SystemExit(main())
