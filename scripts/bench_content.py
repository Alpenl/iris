#!/usr/bin/env python3
"""Compare one devtools build with the reading panel unmounted, open and scrolling.

Requires ffmpeg and the packaged reading-layout and content-reader examples.
The clip is synthetic and silent. All settings, installs and media are disposable.
No screenshots, selected text, attachment paths or clipboard data are collected.
"""

import argparse
import json
import math
from pathlib import Path
import platform
import runpy
import statistics
import subprocess
import sys
import tempfile
import time

SCRIPTS = Path(__file__).resolve().parent
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))
from legacy_snapshot import require_frozen_checkout  # noqa: E402
ROOT = SCRIPTS.parent
BENCH = runpy.run_path(str(SCRIPTS / "bench_workbench.py"))
UI = BENCH["ui"]
check, reply, wait = (UI[name] for name in ("check", "reply", "wait"))
LAYOUT = "example.reading-layout"
READER = "example.content-reader"


def clip(path):
    subprocess.run([
        "ffmpeg", "-nostdin", "-v", "error", "-f", "lavfi", "-i",
        "testsrc2=size=640x360:rate=24:duration=120", "-an", "-c:v", "libx264",
        "-threads", "2", "-preset", "ultrafast", "-pix_fmt", "yuv420p", str(path),
    ], check=True, timeout=90)


def state(session):
    return json.loads(reply(session, "content-state"))


def center(rect):
    x, y, width, height = rect
    check(min(width, height) > 0, f"empty hitbox {rect}")
    return f"{x + width / 2:.1f} {y + height / 2:.1f}"


def click(session, bounds):
    check(reply(session, f"click {center(bounds)}") != "failed", "click rejected")


def perf(session):
    prefix = "[iris/control] perf "
    session.send("perf-json")
    return json.loads(session.wait_for(prefix)[1][len(prefix):])


def playback(session):
    return {name: float(session.get_prop(name)) for name in
            ("time-pos", "frame-drop-count", "decoder-frame-drop-count")}


def measure(session, label, *, scroll=False, mount=None):
    """Sample working set during exactly one host render-probe window."""
    before = playback(session)
    viewport = UI["video_rect"](session)
    check(viewport and min(viewport[2:]) > 0, f"video missing during {label}")
    counters = UI["plugin_counters"](session)
    start = state(session)
    wheel_target = center(start["list"]) if scroll else None
    rss, _, cpu = BENCH["metrics"](session.proc)
    samples = [rss]
    started = time.perf_counter()
    UI["start_render_probe"](session)
    if mount:
        click(session, mount)
    pulses = 0
    first_indices = set()
    peak_rows = 0
    while True:
        if scroll:
            for _ in range(4):
                check(reply(session, f"wheel {wheel_target} -4") != "failed", "wheel rejected")
                pulses += 1
                time.sleep(.015)
        else:
            time.sleep(.06)
        view = state(session)
        if label == "detached":
            check(not view["provider"] and not view["list"], "provider unexpectedly remounted")
        if view["list"]:
            first_indices.add(view["first_index"])
            peak_rows = max(peak_rows, view["rows"])
        current, _, cpu_end = BENCH["metrics"](session.proc)
        samples.append(current)
        probe = perf(session)
        if len(probe["render_intervals_us"]) == 180:
            break
        check(time.perf_counter() - started < 25, "render probe timed out")
    after = playback(session)
    check(after["time-pos"] > before["time-pos"], f"playback stalled during {label}")
    if scroll:
        check(len(first_indices) > 1, "wheel events never moved the first visible row")
        check(peak_rows > start["rows"], "did not fetch a second page")
    if mount:
        check(peak_rows == 2 and probe["peak_images"] > 0, "local SVG fixture did not render")
    times = [n / 1000 for n in probe["render_intervals_us"]]
    check(probe["drop_errors"] == 0, "texture cleanup failed")
    row = dict(
        stage=label, viewport=viewport, render_intervals=len(times),
        p50_ms=round(statistics.median(times), 3),
        p95_ms=sorted(times)[math.ceil(.95 * len(times)) - 1],
        max_ms=max(times), elapsed_s=round(time.perf_counter() - started, 3),
        playback_delta={key: round(after[key] - value, 4) for key, value in before.items()},
        rss_start=samples[0], rss_end=samples[-1], rss_sampled_peak=max(samples),
        cpu_s=round(cpu_end - cpu, 3), peak_images=probe["peak_images"],
        live_images=probe["live_images"], retired_images=probe["retired_images"],
        guest_calls=UI["plugin_counters"](session)["calls"] - counters["calls"],
        wheel_events=pulses, observed_first_indices=len(first_indices),
        peak_retained_rows=peak_rows,
    )
    print(json.dumps(row), flush=True)
    return row


def run(binary, examples):
    packages = {pid: (examples / f"{pid}.irisplugin").resolve(strict=True)
                for pid in (LAYOUT, READER)}
    report = dict(
        platform=platform.platform(), binary_sha256=BENCH["digest"](binary),
        packages_sha256={pid: BENCH["digest"](path) for pid, path in packages.items()},
        scope="One binary, one process, one playing silent H.264 clip, same workbench size",
        limits=("GPUI window render intervals include scheduling, IPC and sampling. "
                "RSS peaks are sampled. Guest calls include all plugin callbacks. "
                "The offline example uses local SVG. No remote fetch or baseline binary."),
    )
    profile = tempfile.TemporaryDirectory(prefix="iris-bench-content-")
    with profile:
        movie = Path(profile.name) / "synthetic.mp4"
        (Path(profile.name) / "settings.conf").write_text("auto_update = off\n", encoding="utf-8")
        clip(movie)
        with UI["IrisHarnessSession"](binary, profile=profile) as session:
            UI["show_test_window"](session)
            for pid, path in packages.items():
                session.install_dev_plugin(path, expected_plugin_id=pid)
            reply(session, f"workbench open {LAYOUT}")
            wait(lambda: reply(session, "workbench"), lambda s: s == "- true 1", "layout consent")
            UI["key"](session, "enter")
            wait(lambda: reply(session, "workbench"),
                 lambda s: s == f"{LAYOUT} false 1", "reading workbench")
            session.open_and_wait(movie)
            report["window"] = session.resize(1180, 720)["window"]
            wait(lambda: UI["video_rect"](session), lambda r: r and min(r[2:]) > 0,
                 "active reading viewport")
            session.start_plugin(READER)
            chooser = wait(lambda: state(session), lambda s: s["choices"].get(READER),
                           "available reader provider")
            check(not chooser["provider"], "a provider mounted without user selection")
            # Keep the JIT, initial media fit and decode startup out of the first sample.
            UI["start_render_probe"](session)
            UI["perf_snapshot"](session)
            stages = [measure(session, "unmounted")]
            stages.append(measure(session, "mount_local_svg", mount=chooser["choices"][READER]))
            thread = wait(lambda: state(session), lambda s: (
                s["provider"] == READER and s["list"] and s["rows"] == 2
                and s["buttons"].get("switch")), "two posts and a list switch")
            stages.append(measure(session, "static"))
            # With no playback frames, the collection reply must itself request a repaint.
            check(session.pause_playback(), "pause before switching to the sample collection")
            click(session, thread["buttons"]["switch"])
            page = wait(lambda: state(session), lambda s: s["list"] and s["rows"] >= 24,
                        "first page received with playback paused")
            report["paused_first_page_rows"] = page["rows"]
            check(reply(session, "mpv set pause no").endswith("ok"), "resume after first page")
            stages.append(measure(session, "scroll", scroll=True))
            click(session, state(session)["change_provider"])
            wait(lambda: state(session), lambda s: (
                not s["provider"] and not s["list"] and s["choices"].get(READER)),
                "detached provider")
            stages.append(measure(session, "detached"))
            report["stages"] = stages
            check(session.query_ui_json()["window"] == report["window"], "workbench resized")
            # The detached observation has no input for 180 frames. Restore
            # foreground input before checking remount, outside the timed run.
            UI["focus_test_window"](session)
            click(session, state(session)["choices"][READER])
            mounted = wait(lambda: state(session), lambda s: (
                s["provider"] == READER and s["list"] and s["rows"] >= 24),
                "reader remount")
            report["remounted_rows"] = mounted["rows"]
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", required=True, type=Path)
    parser.add_argument("--examples", type=Path, default=Path("target/plugin-v2/examples"))
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    try:
        require_frozen_checkout(
            ROOT,
            "bench_content.py",
            replacement="scripts/bench_video_interaction.py or cargo test --locked -p iris --bin iris -- benchmark_100k",
        )
    except ValueError as error:
        parser.error(str(error))
    report = run(args.bin.resolve(strict=True), args.examples)
    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
