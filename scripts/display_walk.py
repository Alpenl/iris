#!/usr/bin/env python3
"""Observe two Windows presenter round trips on a dedicated extended desktop.

Use a devtools Iris build. Requires --allow-desktop-capture. No screenshots,
window titles, device names, or arbitrary desktop colours are written to disk.
"""

import argparse
import ctypes as c
from ctypes import wintypes as w
import json
import math
from pathlib import Path
import re
import runpy
import subprocess
import sys
import tempfile
import time

import behavior_walk as walk
import run_evidence as evidence

# Input, expected album index, expected presenter state. Each key is sent once.
PLAN = [
    ("open", 0, False), ("f12", 0, True), ("console-right", 1, True),
    ("console-escape", 1, False), ("right", 2, False), ("f12", 2, True),
    ("console-left", 1, True), ("console-escape", 1, False), ("left", 0, False),
]
INPUT = ["gpui-key", "targeted-win32-key"]
CAPTURE = "owned-client-points"
PLAYER_TITLES = [f"{name} — Iris" for name in walk.NAMES[:3]]
CONSOLE = "Presenter Control · Display 2 — Iris"
# DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY, direct wired and built-in paths.
DIRECT = {0, 4, 5, 6, 10, 11, 12, 13, 18, 0x80000000}


class Missing(Exception):
    """Only fixed, non-sensitive reason codes."""


def inside(box, bounds):
    l, t, r, b = box
    return bounds[0] <= l < r <= bounds[2] and bounds[1] <= t < b <= bounds[3]


def topology(monitors, outputs):
    if len(monitors) != 2 or len(outputs) != 2 or not set(outputs) <= DIRECT:
        raise Missing("need-two-direct-outputs")
    a, b = monitors
    x, y = a["rect"], b["rect"]
    if (not a["primary"] or b["primary"] or a["id"] == b["id"]
            or any(not m["id"] or m["dpi"] <= 0 or not inside(m["rect"], m["rect"]) for m in monitors)
            or (max(x[0], y[0]) < min(x[2], y[2]) and max(x[1], y[1]) < min(x[3], y[3]))):
        raise Missing("need-extended-desktop")
    work = a.get("work")
    if not work or len(work) != 4 or not inside(work, x):
        raise Missing("missing-operator-work-area")
    if min(work[2] - work[0], work[3] - work[1]) < 160 * a["dpi"] / 96:
        raise Missing("operator-work-area-too-small")


def close_rect(actual, expected):
    return all(abs(a - b) <= 2 for a, b in zip(actual, expected, strict=True))


def console_size(home):
    # open_presenter_control requests a 560 × 380 logical client. Each axis
    # leaves two 24 px margins until it reaches the minimum or runs out of work area.
    l, t, r, b = home["work"]
    scale = home["dpi"] / 96
    return [min(default * scale, max(span - 48 * scale, minimum * scale), span)
            for span, default, minimum in ((r-l, 560, 420), (b-t, 380, 200))]


def check_step(raw, i, frame):
    """Return a specific observed violation. Missing or ambiguous evidence cannot pass."""
    action, card, presenting = PLAN[i]
    previous = raw["steps"][i - 1] if i else None
    initial = raw["steps"][0] if i else frame
    home, audience = raw["monitors"]
    target = audience if presenting else home
    player, console = frame["player"], frame["console"]
    if any(not window["monitor"] or window["dpi"] <= 0 for window in (player, console) if window):
        raise Missing("missing-native-bounds")
    if (frame["action"] != action or not player["hwnd"] or player["pid"] != raw["pid"]
            or console and (not console["hwnd"] or console["pid"] != raw["pid"] or console["hwnd"] == player["hwnd"])
            or frame["sample_hwnd"] != player["hwnd"]):
        raise Missing("unbound-observation")
    shots = frame["samples"]
    if len(shots) != 2 or (observed := walk.identify(shots[0])) is None or walk.identify(shots[1]) != observed:
        raise Missing("unstable-pixels")
    if frame["generation"] <= 0 or frame["render"] <= (previous["render"] if previous else 0):
        raise Missing("stale-render")
    if player["hwnd"] != initial["player"]["hwnd"] or frame["window_id"] != initial["window_id"]:
        return "player-replaced"
    if previous:
        if card != PLAN[i - 1][1]:
            if frame["generation"] <= previous["generation"]:
                raise Missing("stale-media")
        elif frame["generation"] != previous["generation"]:
            return "media-reloaded"
    if player["monitor"] != target["id"]:
        return "wrong-monitor"
    if presenting:
        if not close_rect(player["outer"], audience["rect"]) or not close_rect(player["client"], audience["rect"]):
            return "incomplete-fullscreen"
        if (not console or console["monitor"] != home["id"]
                or not inside(console["client"], home["work"]) or not inside(console["client"], console["outer"])):
            return "wrong-console"
        if console["dpi"] != home["dpi"]:
            return "console-dpi"
        l, t, r, b = console["client"]
        if not close_rect([r-l, b-t], console_size(home)):
            return "console-size"
        if previous["console"] and console["hwnd"] != previous["console"]["hwnd"]:
            return "console-replaced"
    elif console or action == "console-escape" and frame["previous_console_live"]:
        return "console-not-closed"
    elif not i:
        if not inside(player["client"], home["rect"]) or close_rect(player["outer"], home["rect"]):
            raise Missing("need-windowed-start")
    elif any(not close_rect(player[k], initial["player"][k]) for k in ("outer", "client")):
        return "restore-bounds"
    if frame["fullscreen"] != presenting:
        return "fullscreen-state"
    focused = (console or player)["hwnd"]
    if (frame["foreground"] != focused or frame["focus"] != focused
            or frame["active"] == presenting or not presenting and not frame["viewport_focus"]):
        return "wrong-focus"
    l, t, r, b = player["client"]
    if player["dpi"] != target["dpi"] or not close_rect([r-l, b-t], [v * target["dpi"] / 96 for v in frame["view"]]):
        return "viewport-dpi"
    if observed != card:
        return "displayed-content"
    if frame["index"] != card or player["card"] != card:
        return "wrong-media"


def check_source(raw):
    if not raw["commit"] or not evidence.COMMIT.fullmatch(raw["commit"]) or raw["dirty"] is not False:
        raise Missing("need-clean-source")


def judge(raw):
    topology(raw["monitors"], raw["outputs"])
    check_source(raw)
    if raw["end_commit"] != raw["commit"] or raw["end_dirty"] is not False:
        raise Missing("source-changed")
    if (raw["platform"] != "windows" or raw["capture"] != CAPTURE or raw["input"] != INPUT
            or raw["pid"] <= 0 or raw["exit_code"] != 0 or not 0 < len(raw["steps"]) <= len(PLAN)):
        raise Missing("incomplete-run")
    for i, frame in enumerate(raw["steps"]):
        if reason := check_step(raw, i, frame):
            return dict(status="failed", reason=reason, step=i + 1)
    if len(raw["steps"]) != len(PLAN):
        raise Missing("missing-step")
    return dict(status="passed")


class MonitorInfo(c.Structure):
    _fields_ = [("size", w.DWORD), ("rect", w.RECT), ("work", w.RECT), ("flags", w.DWORD)]


class GuiThreadInfo(c.Structure):
    _fields_ = [("size", w.DWORD), ("flags", w.DWORD), ("active", w.HWND),
                ("focus", w.HWND), ("other", w.HWND * 4), ("caret", w.RECT)]


class DisplayPath(c.Structure):
    # DISPLAYCONFIG_PATH_INFO. Source and target keys each include adapter LUID and id.
    _fields_ = [("source", w.DWORD * 3), ("source_mode_flags", w.DWORD * 2),
                ("target", w.DWORD * 3), ("mode", w.DWORD), ("technology", w.DWORD),
                ("rotation_to_scanline", w.DWORD * 5), ("available", w.BOOL),
                ("target_status", w.DWORD), ("flags", w.DWORD)]


def rect(r):
    return [r.left, r.top, r.right, r.bottom]


class Desktop:
    def __init__(self):
        u = self.user = c.WinDLL("user32")
        self.gdi, self.shcore = c.WinDLL("gdi32"), c.WinDLL("shcore")
        per_monitor_v2 = c.c_void_p(-4)
        u.GetThreadDpiAwarenessContext.restype = w.HANDLE
        u.SetProcessDpiAwarenessContext(per_monitor_v2)
        current = w.HANDLE(u.GetThreadDpiAwarenessContext())
        if not u.AreDpiAwarenessContextsEqual(current, per_monitor_v2) or u.GetSystemMetrics(0x1000):
            raise Missing("need-local-per-monitor-v2")
        for fn in (u.GetForegroundWindow, u.GetAncestor, u.WindowFromPoint, u.MonitorFromWindow, u.GetDC):
            fn.restype = w.HANDLE
        u.WindowFromPoint.argtypes = [w.POINT]
        self.gdi.GetPixel.argtypes = [w.HDC, c.c_int, c.c_int]
        u.ReleaseDC.argtypes = [w.HWND, w.HDC]

    def displays(self):
        u = self.user
        n, m = w.UINT(), w.UINT()
        # QDC_ONLY_ACTIVE_PATHS. Reject clone sources and indirect/virtual outputs.
        if u.GetDisplayConfigBufferSizes(2, c.byref(n), c.byref(m)) or n.value < 2:
            raise Missing("need-two-active-paths")
        paths = (DisplayPath * n.value)()
        modes = (c.c_uint64 * 8 * m.value)()  # DISPLAYCONFIG_MODE_INFO, 64 bytes
        if u.QueryDisplayConfig(2, c.byref(n), paths, c.byref(m), modes, None) or n.value != 2:
            raise Missing("need-two-active-paths")
        paths = paths[:n.value]
        if (not all(p.available and p.flags & 1 for p in paths)
                or len({tuple(p.source) for p in paths}) != 2 or len({tuple(p.target) for p in paths}) != 2):
            raise Missing("need-extended-paths")
        monitors = []

        @c.WINFUNCTYPE(w.BOOL, w.HANDLE, w.HDC, c.POINTER(w.RECT), w.LPARAM)
        def visit(handle, *_):
            info = MonitorInfo(c.sizeof(MonitorInfo))
            x, y = w.UINT(), w.UINT()
            if (not u.GetMonitorInfoW(w.HANDLE(handle), c.byref(info))
                    or self.shcore.GetDpiForMonitor(w.HANDLE(handle), 0, c.byref(x), c.byref(y)) or x.value != y.value):
                return False
            monitors.append(dict(id=handle, rect=rect(info.rect), work=rect(info.work),
                                 primary=bool(info.flags & 1), dpi=x.value))
            return True

        if not u.EnumDisplayMonitors(None, None, visit, 0):
            raise Missing("monitor-query")
        monitors.sort(key=lambda m: not m["primary"])
        outputs = sorted(p.technology for p in paths)
        topology(monitors, outputs)
        return monitors, outputs

    def owner(self, hwnd):
        pid = w.DWORD()
        self.user.GetWindowThreadProcessId(w.HWND(hwnd), c.byref(pid))
        return pid.value

    def hit(self, point, hwnd, pid):
        hit = self.user.WindowFromPoint(point)
        return (hit and self.owner(hit) == pid and self.user.GetAncestor(w.HWND(hit), 2) == hwnd
                and self.owner(hwnd) == pid)

    def windows(self, proc):
        """Never query a foreign window title or record a foreign focus handle."""
        u, pid = self.user, proc.pid
        own = []
        if proc.poll() is not None:
            raise Missing("player-exited")

        @c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
        def visit(hwnd, _):
            if self.owner(hwnd) == pid and u.IsWindowVisible(w.HWND(hwnd)):
                own.append(hwnd)
            return True

        gui = GuiThreadInfo(c.sizeof(GuiThreadInfo))
        if (not u.EnumWindows(visit, 0) or not u.GetGUIThreadInfo(0, c.byref(gui))
                or gui.active not in own or gui.focus not in own or u.GetForegroundWindow() != gui.active):
            return None
        result = dict(foreground=gui.active, focus=gui.focus, player=None, console=None)
        for hwnd in own:
            handle, title = w.HWND(hwnd), c.create_unicode_buffer(100)
            outer, client, start = w.RECT(), w.RECT(), w.POINT()
            if (self.owner(hwnd) != pid or u.IsIconic(handle) or not u.GetWindowTextW(handle, title, len(title))
                    or not u.GetWindowRect(handle, c.byref(outer)) or not u.GetClientRect(handle, c.byref(client))
                    or not u.ClientToScreen(handle, c.byref(start))):
                return None
            x, y = start.x, start.y
            window = dict(hwnd=hwnd, pid=pid, monitor=u.MonitorFromWindow(handle, 0),
                          dpi=u.GetDpiForWindow(handle), outer=rect(outer),
                          client=[x, y, x + client.right, y + client.bottom])
            if (not window["monitor"] or not window["dpi"] or min(client.right, client.bottom) <= 0
                    or not self.hit(w.POINT(x + client.right // 2, y + client.bottom // 2), hwnd, pid)):
                return None
            if title.value == CONSOLE and not result["console"]:
                result["console"] = window
            elif title.value in PLAYER_TITLES and not result["player"]:
                result["player"] = dict(window, card=PLAYER_TITLES.index(title.value))
            else:
                return None
        return result if result["player"] else None

    def console_key(self, proc, hwnd, action):
        u = self.user
        key = {"console-escape": 0x1B, "console-left": 0x25, "console-right": 0x27}[action]
        scan = u.MapVirtualKeyW(key, 0)
        if not scan:
            raise Missing("console-key-unmapped")
        flags = 1 | (scan << 16) | (0 if key == 0x1B else 1 << 24)
        for message, mask in ((0x100, 0), (0x101, 0xC0000000)):
            # Escape may already have destroyed its own receiver before key-up.
            now = self.windows(proc)
            if mask and key == 0x1B and not u.IsWindow(w.HWND(hwnd)):
                return
            if (not now or not now["console"] or now["console"]["hwnd"] != hwnd
                    or now["focus"] != hwnd or now["foreground"] != hwnd or self.owner(hwnd) != proc.pid
                    or not u.PostMessageW(w.HWND(hwnd), message, w.WPARAM(key), w.LPARAM(flags | mask))):
                raise Missing("console-input-unavailable")

    def pixels(self, proc, player, viewport, view):
        """Sample only verified player client points. Discard any unidentified colours."""
        l, t, r, b = player["client"]
        x, y, width, height = viewport
        offset = min(width, height) / 6
        hwnd = player["hwnd"]
        dc = self.user.GetDC(None)
        if not dc:
            raise Missing("desktop-dc")
        rgb = []
        try:
            for dx, dy in ((-1, -1), (1, -1), (-1, 1), (1, 1)):
                pt = w.POINT(l + int((x + width/2 + offset*dx) * (r-l) / view[0]),
                             t + int((y + height/2 + offset*dy) * (b-t) / view[1]))
                if not (l <= pt.x < r and t <= pt.y < b and self.hit(pt, hwnd, proc.pid)):
                    return None
                color = self.gdi.GetPixel(dc, pt.x, pt.y)
                if color == -1 or not self.hit(pt, hwnd, proc.pid):
                    return None
                rgb.append([color >> shift & 255 for shift in (0, 8, 16)])
        finally:
            self.user.ReleaseDC(None, dc)
        return rgb if walk.identify(rgb) is not None else None


def media(session):
    state = walk.interaction(session)
    generation, index = state["photo_generation"], state["photo_ready_index"]
    if (state["privacy"] and state["media_ready"] and state["photo_native"] and not state["photo_upgrading"]
            and generation > 0 and state["photo_viewport_scene"] == [generation, True]
            and index is not None and index == state["photo_committed_index"] == state["photo_target_index"]):
        return dict(window_id=state["window_id"], generation=generation, index=index,
                    active=state["active"], viewport_focus=state["viewport_focus"])


def observe(session, desktop, raw, i):
    """Require stable geometry and two independent colour reads, allowing a compositor handoff."""
    action, card, _ = PLAN[i]
    last = raw["steps"][-1] if i else None
    previous = None

    def read():
        nonlocal previous
        before = media(session)
        if not before or last and card != PLAN[i - 1][1] and before["generation"] <= last["generation"]:
            previous = None
            return None
        line = walk.reply(session, "state")
        fullscreen = re.search(r"\bfullscreen=(true|false)\b", line)
        geometry = re.search(r"renders=(\d+) win=\(([\d.]+),([\d.]+)\)", line)
        viewport = walk.frames.video_rect(line)
        native = desktop.windows(session.proc)
        if (not fullscreen or not geometry or int(geometry[1]) <= (last["render"] if last else 0)
                or not native or not viewport or len(viewport) != 4 or min(viewport[2:]) <= 0
                or "visibility=shown" not in line):
            previous = None
            return None
        view = [float(geometry[2]), float(geometry[3])]
        if not all(math.isfinite(v) and v > 0 for v in view):
            raise Missing("invalid-viewport")
        if desktop.displays() != (raw["monitors"], raw["outputs"]):
            raise Missing("topology-changed")
        pixels = desktop.pixels(session.proc, native["player"], viewport, view)
        if not pixels or native != desktop.windows(session.proc) or before != media(session):
            previous = None
            return None
        frame = dict(**before, **native, action=action, view=view, fullscreen=fullscreen[1] == "true",
                     sample_hwnd=native["player"]["hwnd"])
        if action == "console-escape":
            handle = last["console"]["hwnd"]
            live = desktop.user.IsWindow(w.HWND(handle))
            if live and desktop.owner(handle) != session.proc.pid:
                raise Missing("console-identity-changed")
            frame["previous_console_live"] = bool(live)
        if not previous or previous[0] != frame or walk.identify(previous[1]) != walk.identify(pixels):
            previous = frame, pixels, time.monotonic()
            return None
        result = dict(frame, render=int(geometry[1]), samples=[previous[1], pixels])
        # Do not classify an in-flight transition as a stable counterexample.
        settle = 1.5 if check_step(raw, i, result) else 0.2
        return result if time.monotonic() - previous[2] >= settle else None

    try:
        return walk.wait(read, bool, "stable owned display frame", timeout=12, interval=0.08)
    except AssertionError:
        raise Missing("no-stable-observation") from None


def play(binary, desktop, raw):
    profile = tempfile.TemporaryDirectory(prefix="iris-display-")
    with profile as folder:
        root = Path(folder)
        (root / "settings.conf").write_text(
            "auto_update=off\nprivacy_mode=true\nlocale=en\naudio_device=null\nmuted=true\n"
            "telemetry_enabled=false\ntelemetry_errors=false\n"
            "window_x=64\nwindow_y=56\nwindow_width=760\nwindow_height=480\nfit_window_to_video=off\n"
            "photo_filmstrip=false\nsort_by=name\nsort_order=asc\n", encoding="utf-8")
        paths = walk.fixtures(root)[:3]
        raw["fixtures"] = {p.name: evidence.file_sha256(p) for p in paths}
        with walk.UI["IrisHarnessSession"](binary, profile=profile) as session:
            raw["pid"] = session.proc.pid
            walk.UI["focus_test_window"](session)
            for i, (action, _, _) in enumerate(PLAN):
                raw["attempted"] = i + 1
                if action == "open":
                    walk.reply(session, f"open {paths[0]}")
                else:
                    previous = raw["steps"][-1]
                    native = desktop.windows(session.proc)
                    if not native or any(previous[k] != v for k, v in native.items()):
                        raise Missing("window-changed")
                    if action.startswith("console-"):
                        desktop.console_key(session.proc, previous["console"]["hwnd"], action)
                    else:
                        walk.UI["key"](session, action)
                frame = observe(session, desktop, raw, i)
                raw["steps"].append(frame)
                if check_step(raw, i, frame):
                    break
            session.send("quit")
            raw["exit_code"] = session.proc.wait(timeout=12)
        if any(evidence.file_sha256(p) != raw["fixtures"][p.name] for p in paths):
            raise Missing("input-changed")


def collect(binary, *, allow_desktop_capture=False):
    platform, arch = evidence.host()
    raw = dict(platform=platform, arch=arch, status="skipped", steps=[], exit_code=None,
               input=INPUT, capture=CAPTURE,
               unverified=["physical-input", "panel-scanout", "hotplug", "restart"])
    try:
        if sys.platform != "win32":
            raise Missing("unsupported-platform")
        if not allow_desktop_capture:
            raise Missing("desktop-permission-required")
        if not binary.is_file():
            raise Missing("missing-input")
        desktop = Desktop()
        raw["monitors"], raw["outputs"] = desktop.displays()
        probe = runpy.run_path(str(walk.ROOT / ".github/actions/photo-desktop/probe.py"))
        if reason := probe["windows"]():
            raise Missing(reason)
        raw["executable_sha256"] = evidence.file_sha256(binary)
        raw["commit"], raw["dirty"] = evidence.source_state(walk.ROOT)
        check_source(raw)
        if raw["monitors"][0]["dpi"] == raw["monitors"][1]["dpi"]:
            raw["unverified"].append("mixed-dpi")
        play(binary.resolve(), desktop, raw)
        if evidence.file_sha256(binary) != raw["executable_sha256"]:
            raise Missing("input-changed")
        raw["end_commit"], raw["end_dirty"] = evidence.source_state(walk.ROOT)
        raw.update(judge(raw))
    except Missing as exc:
        raw["reason"] = str(exc)
    except (OSError, RuntimeError, AssertionError, ValueError, KeyError, TypeError, AttributeError,
            IndexError, subprocess.SubprocessError, c.ArgumentError) as exc:
        raw["reason"] = evidence.failure_reason(exc)
    if raw["status"] == "skipped":
        raw["unverified"].append("presenter-cycle")
    return raw


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--output", type=Path, help="optional new local JSON file")
    parser.add_argument("--allow-desktop-capture", action="store_true")
    args = parser.parse_args()
    raw = collect(args.binary, allow_desktop_capture=args.allow_desktop_capture)
    result = json.dumps(raw, allow_nan=False)
    if args.output:
        try:
            with args.output.open("x", encoding="utf-8") as stream:
                stream.write(result + "\n")
        except OSError:
            print(json.dumps(dict(status="skipped", reason="output-unavailable")))
            return 2
    print(result)
    return walk.EXIT[raw["status"]]


if __name__ == "__main__":
    raise SystemExit(main())
