#!/usr/bin/env python3
"""Alternate two devtools release binaries on the same visible desktop.

Use a 24 s 1280x720 red H.264 clip with AAC audio. Each run uses a new process
and disposable settings. Timing includes IPC and sampling, not panel scanout.
"""

import argparse
from contextlib import contextmanager
import ctypes as c
import hashlib
import json
import os
from pathlib import Path
import platform
import runpy
import sys
import tempfile
import time

SCRIPTS = Path(__file__).resolve().parent
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))
from legacy_snapshot import require_frozen_checkout  # noqa: E402
ROOT = SCRIPTS.parent
ui = runpy.run_path(str(SCRIPTS / "test-window-interactions.py"))
metrics = runpy.run_path(str(SCRIPTS / "benchmark-plugin-v2.py"))["sample_process_metrics"]


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


@contextmanager
def idle_counters(pid):
    if sys.platform == "darwin":
        lib = c.CDLL("/usr/lib/libproc.dylib")

        def read():
            # rusage_info_v0 starts with a UUID, user and system CPU time.
            buf = (c.c_uint64 * 32)()
            if lib.proc_pid_rusage(pid, 0, c.byref(buf)):
                raise OSError("proc_pid_rusage failed")
            return dict(process_package_wakes=buf[4], process_interrupt_wakes=buf[5])

        yield read
        return

    from ctypes import wintypes as wt
    pdh = c.WinDLL("pdh")

    class Raw(c.Structure):
        _fields_ = [("status", wt.DWORD), ("timestamp", wt.FILETIME), ("first", c.c_int64),
                    ("second", c.c_int64), ("multiple", wt.DWORD)]

    def checked(status):
        if status:
            raise OSError(f"PDH status {status:#x}")

    # Raw cumulative transitions across all cores. These include other
    # processes and are deliberately kept separate from Iris process metrics.
    query = wt.HANDLE()
    checked(pdh.PdhOpenQueryW(None, 0, c.byref(query)))
    counters = {}
    try:
        for state in (1, 2, 3):
            counter = wt.HANDLE()
            name = rf"\Processor Information(_Total)\C{state} Transitions/sec"
            checked(pdh.PdhAddEnglishCounterW(query, name, 0, c.byref(counter)))
            counters[f"system_c{state}_transitions"] = counter

        def read():
            checked(pdh.PdhCollectQueryData(query))
            values = {}
            for name, counter in counters.items():
                raw = Raw()
                checked(pdh.PdhGetRawCounterValue(counter, None, c.byref(raw)))
                if raw.status not in (0, 1):
                    raise OSError(f"{name} unavailable ({raw.status:#x})")
                values[name] = raw.first
            return values

        yield read
    finally:
        pdh.PdhCloseQuery(query)


def windows_pixel(pid):
    """Read one unobstructed pixel of the pinned Iris window, even if another app has focus."""
    from ctypes import wintypes as wt
    user = c.WinDLL("user32")
    user.WindowFromPoint.restype = wt.HWND
    user.WindowFromPoint.argtypes = [wt.POINT]
    user.GetDC.restype = wt.HDC
    gdi = c.WinDLL("gdi32")
    gdi.GetPixel.argtypes = [wt.HDC, c.c_int, c.c_int]
    user.ReleaseDC.argtypes = [wt.HWND, wt.HDC]
    def owned(hwnd):
        owner = wt.DWORD()
        user.GetWindowThreadProcessId(wt.HWND(hwnd), c.byref(owner))
        return owner.value == pid

    # The video underlay and GPUI window share a process. During a fit
    # their positions can change, so resolve and verify the point each time.
    pt = None

    @c.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)
    def find(hwnd, _):
        nonlocal pt
        handle = wt.HWND(hwnd)
        rect = wt.RECT()
        if (owned(hwnd) and user.IsWindowVisible(handle) and not user.IsIconic(handle)
                and user.GetClientRect(handle, c.byref(rect)) and min(rect.right, rect.bottom) > 100):
            center = wt.POINT(rect.right // 2, rect.bottom // 2)
            if user.ClientToScreen(handle, c.byref(center)) and owned(user.WindowFromPoint(center)):
                pt = center
                return False
        return True

    user.EnumWindows(find, 0)
    if pt is None:
        raise RuntimeError("Iris center is not visible on the desktop")
    dc = user.GetDC(None)
    try:
        color = gdi.GetPixel(dc, pt.x, pt.y)
        if color == -1:
            raise RuntimeError("desktop pixel unavailable")
        return color & 255, color >> 8 & 255, color >> 16 & 255
    finally:
        user.ReleaseDC(None, dc)


def red(session):
    if os.name == "nt":
        r, g, b = windows_pixel(session.proc.pid)
    else:
        path = session.private_dir / "frame.png"
        path.unlink(missing_ok=True)
        if not session.snap(path):
            raise RuntimeError("window snapshot failed")
        image = ui["ui"]["load_image_rgb"](path)
        i = 3 * ((image.height // 2) * image.width + image.width // 2)
        r, g, b = image.rgb[i:i + 3]
    return r > 160 and max(g, b) < 80


def elapsed(ns):
    return round((time.perf_counter_ns() - ns) / 1e6, 3)


def measure(binary, movie, row):
    wait = ui["wait"]
    with tempfile.TemporaryDirectory(prefix="iris-bench-") as folder:
        log = Path(folder) / "stderr.log"
        # Supplying a disposable profile selects the harness's 2 ms connection retry.
        profile = tempfile.TemporaryDirectory(dir=folder)
        with profile:
            (Path(profile.name) / "settings.conf").write_text("auto_update = off\n", encoding="utf-8")
            with ui["IrisHarnessSession"](binary, profile=profile, log_path=log) as session:
                row["connected_ms"] = elapsed(session.launch_started_ns)
                session.query_ui_json()
                row["first_ui_ms"] = elapsed(session.launch_started_ns)
                time.sleep(1)
                ui["show_test_window"](session)
                session.resize(960, 640)
                time.sleep(1.5)
                with idle_counters(session.proc.pid) as read:
                    before = read()
                    rss, _, cpu = metrics(session.proc)
                    idle = time.perf_counter_ns()
                    time.sleep(5)
                    row["idle_ms"] = elapsed(idle)
                    after = read()
                    row.update({k: after[k] - v for k, v in before.items()})
                    row.update(idle_rss=rss, idle_cpu_ms=round((metrics(session.proc)[2] - cpu) * 1000, 3))
                ui["check"](not red(session), "unexpected red before opening")
                start = time.perf_counter_ns()
                session.send(f"open {movie}")
                wait(lambda: session.get_prop("video-out-params/dw"), lambda x: x == "1280",
                     "video configuration", interval=0.002)
                row["vo_ms"] = elapsed(start)
                wait(lambda: ui["reply"](session, "window-visibility"), lambda v: v in ("visible", "shown"),
                     "visibility after fit", interval=0.002)
                row["last_nonred_ms"] = 0
                while not red(session):
                    row["last_nonred_ms"] = elapsed(start)
                    if row["last_nonred_ms"] > 6000:
                        raise TimeoutError(f"missing red frame, visibility={ui['reply'](session, 'window-visibility')}")
                    time.sleep(0.002)
                row["red_ms"] = elapsed(start)
                time.sleep(2)
                row["play_rss"] = metrics(session.proc)[0]
                for name in ("time-pos", "audio-pts", "audio-out-params/samplerate", "paused-for-cache",
                             "frame-drop-count", "decoder-frame-drop-count"):
                    row[name] = session.get_prop(name)
                ui["check"](float(row["time-pos"]) > 1 and float(row["audio-pts"]) > 1, "missing A/V")
                for stage in ("first", "repeat", "pointer"):
                    if stage == "pointer":
                        session.move_mouse(350, 290)
                        time.sleep(0.2)
                    start = time.perf_counter_ns()
                    ui["key"](session, "space")
                    row[stage + "_dispatch_ms"] = elapsed(start)
                    wait(lambda: session.get_prop("pause"), lambda p: p == "yes", "pause", interval=0.001)
                    row[stage + "_pause_ms"] = elapsed(start)
                    ui["key"](session, "space")
                    wait(lambda: session.get_prop("pause"), lambda p: p == "no", "resume")
                    time.sleep(0.35)
        row["underrun_warnings"] = sum("iris::mpv" in line and "underrun" in line.lower()
                                       for line in log.read_text(encoding="utf-8", errors="replace").splitlines())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("baseline", "candidate", "movie", "output"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--pairs", type=int, default=6, help="Measured pairs after one warmup pair")
    parser.add_argument("--allow-desktop-capture", action="store_true")
    args = parser.parse_args()
    if sys.platform not in ("darwin", "win32") or args.pairs < 1:
        parser.error("requires macOS or Windows and at least one measured pair")
    if os.name == "nt" and not args.allow_desktop_capture:
        parser.error("use --allow-desktop-capture on an isolated Windows desktop")
    try:
        require_frozen_checkout(
            ROOT,
            "bench_workbench.py",
            replacement="scripts/bench_video_interaction.py or cargo test --locked -p iris --bin iris -- benchmark_100k",
        )
    except ValueError as error:
        parser.error(str(error))
    binaries = dict(baseline=args.baseline.resolve(), candidate=args.candidate.resolve())
    report = dict(system=sys.platform, arch=platform.machine(), movie_sha256=digest(args.movie),
                  binaries={k: dict(bytes=p.stat().st_size, sha256=digest(p)) for k, p in binaries.items()},
                  samples=[])
    for index in range(args.pairs + 1):
        for label in (binaries if index % 2 == 0 else reversed(binaries)):
            row = dict(build=label, pair=index, warmup=index == 0)
            time.sleep(1)
            measure(binaries[label], args.movie.resolve(), row)
            report["samples"].append(row)
            args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
            print(json.dumps(row), flush=True)


if __name__ == "__main__":
    main()
