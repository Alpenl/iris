"""Candidate Linux observations, never an approved visual baseline.

Use a devtools binary. One isolated seek trial records the GPUI viewport
and decoded frames. A fresh launch of that binary on the same private
display checks AT-SPI and small composited samples from synthetic inputs.
"""

import argparse
from contextlib import closing
import ctypes as c
from itertools import groupby
import json
import math
import os
from pathlib import Path
import re
import runpy
import secrets
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[3]
PROBES = ROOT / "tests/probes"
sys.path.insert(0, str(ROOT / "scripts"))
try:
    import bench_video_interaction as seek
    from display_walk import close_rect, inside
    import performance as perf
    import probe_linux_atspi as ax
    import probe_linux_session as linux
    import probe_native_window as native
    from probe_photo_window import make_strip
    from run_evidence import DIGEST, source_state
finally:
    del sys.path[0]

platform = runpy.run_path(str(PROBES / "platform/run.py"))
gallery = runpy.run_path(str(PROBES / "linux_gallery/run.py"))
SESSIONS = ("linux-x11", "linux-wayland")
PENDING = "pending-human-review"
FOCUS = [("transport", 43), ("seek-field", 79), ("transport", 43),
         ("photo-in", 43), ("photo-fit", 62), ("photo-actual", 62)]
PHOTO = [(2, "fit", "magenta"), (2, "actual", "magenta"), (2, "zoom", "magenta"),
         (3, "fit", "green"), (2, "fit", "magenta")]


class InvalidSample(ValueError):
    """Fixed messages only, without child process output, titles or paths."""


def require(condition, reason):
    if not condition:
        raise InvalidSample(reason)


def rectangle(box, bounds):
    return (type(box) is list and len(box) == 4 and all(type(v) is int for v in box)
            and inside(box, bounds))


def viewport(inventory, trial):
    session = inventory["target"]
    require(session in SESSIONS and type(trial) is list and len(trial) == 4, "missing Linux trial")
    fields = trial[2].split(" ")
    require(len(fields) == 16, "incomplete native proof")
    nonce = fields[1]
    require(re.fullmatch("[0-9a-f]{16}", nonce), "invalid trial identity")
    fields, _ = seek.parse_proof(session, nonce, 0, trial)
    backend, debug, arch, width, height, scale, decoder = fields
    require(arch == inventory["observed"]["architecture"], "wrong architecture")
    return dict(logical=[float(width), float(height)], scale=float(scale),
                graphics=backend.split()[-1], decoder=decoder, debug=debug == "true")


def validate_observations(session, view, data):
    require(set(data) == {"sample_surface_px", "screen_rect", "focus", "video", "photo_stage", "photos"},
            "unexpected observation")
    scale = view["scale"]
    width, height = (round(v * scale) for v in view["logical"])
    size = [0, 0, width, height]
    limit = [0, 0, 1366, 900] if session == "linux-x11" else [0, 0, 1280, 800]
    require(inside(size, limit) and min(view["logical"]) >= 280, "invalid viewport")
    screen = data["screen_rect"]
    canvas = data["sample_surface_px"]
    require(type(canvas) is list and len(canvas) == 2 and all(type(v) is int for v in canvas)
            and inside(size, [0, 0, *canvas]) and inside([0, 0, *canvas], [0, 0, 1366, 900]),
            "invalid sampling surface")
    if session == "linux-x11":
        require(rectangle(screen, limit) and [screen[2] - screen[0], screen[3] - screen[1]] == canvas
                and close_rect(canvas, [width, height]), "different X11 client size")
    else:
        require(screen is None, "Wayland does not publish the global window position")
    for (identity, role, box), expected in zip(data["focus"], FOCUS, strict=True):
        require(type(role) is int and (identity, role) == expected and rectangle(box, size),
                "invalid focused component")
    require(close_rect(data["focus"][0][2], data["focus"][2][2]), "transport focus moved after seek")
    for (second, red, blue), (target, color) in zip(data["video"], [(1.5, "red"), (8, "blue")], strict=True):
        require(type(second) is float and math.isfinite(second) and abs(target - second) < 0.05
                and type(red) is int and type(blue) is int
                and (13 <= red <= 16 and blue == 0 if color == "red" else 13 <= blue <= 16 and red == 0),
                "wrong paused clock or composited plate")
    # Current Linux chrome has a 36px header, 30px batch row and 36px toolbar.
    stage = data["photo_stage"]
    require(rectangle(stage, size) and close_rect(stage, [0, 66 * scale, width, height - 36 * scale]),
            "image area clipped or inconsistent with the measured viewport")
    fit = min(width / 480, (view["logical"][1] - 102) * scale / 2400)
    for (item, percent, color, band), (expected, mode, tint) in zip(data["photos"], PHOTO, strict=True):
        ratio = {"fit": fit, "actual": 1.0, "zoom": 2 ** 0.25}[mode]
        require(all(type(v) is int for v in (item, percent, band)) and item == expected and color == tint
                and percent == round(100 * ratio) and abs(band - min(width, 480 * ratio)) <= 8,
                "wrong queue occurrence, photo color or physical zoom")


def record(inventory, binary, inputs, trial, observations):
    inventory = platform["verify"](inventory)
    view = viewport(inventory, trial)
    validate_observations(inventory["target"], view, observations)
    require(DIGEST.fullmatch(binary) and len(inputs) == 3 and len(set(inputs)) == 3
            and inputs[0] == seek.CLIP_SHA256 and all(DIGEST.fullmatch(h) for h in inputs), "bad identity")
    sample = dict(schema="iris.linux-visual-sample/1", tasks=["M0-2a", "M1-2a"],
                  decision=PENDING, old_reference=None, scope="private-virtual-display",
                  collector_sha256=perf.digest(Path(__file__)),
                  inventory=inventory, binary_sha256=binary, input_sha256=inputs, trial=trial,
                  viewport=view, observations=observations)
    sample["receipt_sha256"] = perf.receipt_digest(sample)
    return sample


def verify(data):
    expected = record(data["inventory"], data["binary_sha256"], data["input_sha256"],
                      data["trial"], data["observations"])
    require(json.dumps(data, sort_keys=True) == json.dumps(expected, sort_keys=True), "invalid record")
    return expected


def compare(reference, candidate):
    a, b = verify(reference), verify(candidate)
    require(a["trial"][2].split()[1] != b["trial"][2].split()[1], "same capture")
    require(a["input_sha256"] == b["input_sha256"]
            and a["inventory"]["observed"] == b["inventory"]["observed"]
            and all(platform["complete"](r["inventory"]) for r in (a, b))
            and all(a["viewport"][k] == b["viewport"][k] for k in ("graphics", "decoder", "debug")),
            "incompatible or incomplete environment")
    def metrics(sample):
        return dict(sample["observations"], viewport=sample["viewport"], decoded_pixels=sample["trial"][1::2])
    before, after = metrics(a), metrics(b)
    changes = {key: dict(before=before[key], after=after[key]) for key in before if before[key] != after[key]}
    return dict(decision=PENDING, session=b["inventory"]["target"], changes=changes,
                reference_sha256=a["receipt_sha256"], candidate_sha256=b["receipt_sha256"],
                binary_changed=a["binary_sha256"] != b["binary_sha256"])


def load(path):
    require(path.is_file() and path.stat().st_size <= 32768, "expected a small sample")
    return verify(json.loads(path.read_bytes(), object_pairs_hook=platform["unique"]))


def save(path, data):
    raw = json.dumps(verify(data), sort_keys=True, indent=2, allow_nan=False)
    with path.open("x", encoding="utf-8") as stream:
        stream.write(raw + "\n")


def client(display, session, pid):
    """X11 has an owned client. Wayland has only a private Weston canvas."""
    require(display.active() and display.window != display.root, "missing private client")
    x = linux.library("libX11.so.6")
    api, ptr, xid, integer = linux.api, linux.PTR, linux.XID, linux.INT
    geometry = api(x, "XGetGeometry", integer, ptr, xid, c.POINTER(xid),
                   c.POINTER(integer), c.POINTER(integer), *(c.POINTER(c.c_uint),) * 4)
    root, left, top = xid(), integer(), integer()
    width, height, border, depth = (c.c_uint() for _ in range(4))
    require(geometry(display.display, display.window, c.byref(root), c.byref(left), c.byref(top),
                     c.byref(width), c.byref(height), c.byref(border), c.byref(depth))
            and root.value == display.root and depth.value in (24, 32)
            and 128 <= width.value <= 1366 and 128 <= height.value <= 900, "invalid private surface")
    size = width.value, height.value
    if session == "linux-wayland":
        # AccessKit cannot expose a Wayland global origin. Never substitute
        # the location of the outer X window for the player's rectangle.
        return size, None
    atom = api(x, "XInternAtom", xid, ptr, linux.STR, integer)(display.display, b"_NET_WM_PID", 1)
    prop = api(x, "XGetWindowProperty", integer, ptr, xid, xid, c.c_long, c.c_long, integer, xid,
               c.POINTER(xid), c.POINTER(integer), c.POINTER(xid), c.POINTER(xid), c.POINTER(ptr))
    kind, bits, count, remaining, data = xid(), integer(), xid(), xid(), ptr()
    try:
        require(atom and prop(display.display, display.window, atom, 0, 1, 0, 6, c.byref(kind),
                              c.byref(bits), c.byref(count), c.byref(remaining), c.byref(data)) == 0
                and kind.value == 6 and bits.value == 32 and count.value == 1 and not remaining.value
                and data and c.cast(data, c.POINTER(xid))[0] == pid, "unrelated X11 window")
    finally:
        if data:
            api(x, "XFree", integer, ptr)(data)
    return size, [left.value, top.value, left.value + width.value, top.value + height.value]


def read_pixels(display, area, points):
    require(display.active() and display.window != display.root, "unowned display")
    x, y, width, height = area
    require((width == height == 128) or (height == 1 and 0 < width <= 1366), "excessive sample")
    image = display.image(display.display, display.window, x, y, width, height, -1, 2)
    require(image, "private pixels unavailable")
    try:
        return [display.pixel(image, i, j) for i, j in points]
    finally:
        display.destroy(image)


def plate_counts(pixels, color):
    if len(pixels) != 16 or not linux.plate(pixels, color):
        return None
    return [sum(((p >> channel) & 255) >= 175 and ((p >> 8) & 255) <= 80
                and ((p >> (16 - channel)) & 255) <= 80 for p in pixels) for channel in (16, 0)]


def visible_band(rows):
    """Require a contiguous band on six scanlines. A thin stripe cannot qualify."""
    candidates = {}
    recent = {"green": [], "magenta": []}
    for row in rows:
        widths = dict.fromkeys(recent, 0)
        for name, pixels in groupby(row, gallery["tint"]):
            if name:
                widths[name] = max(widths[name], 4 * sum(1 for _ in pixels))
        for name, size in widths.items():
            recent[name] = (recent[name] + [size])[-6:]
            if len(recent[name]) == 6 and min(recent[name]) >= 40:
                candidates[name] = max(candidates.get(name, 0), min(recent[name]))
    if len(candidates) == 1:
        return next(iter(candidates.items()))


class Probe(gallery["Gallery"]):
    def bounds(self, node):
        self.guard(node)
        # Component.GetExtents(Window) uses physical window-local coordinates.
        x, y, w, h = self.call(node, "Component", "GetExtents", "(iiii)", "(uint32 1,)")
        return [x, y, x + w, y + h]

    def focused_box(self, node):
        tree = self.guard(node)
        require(tree.focus == node.path, "unfocused component")
        identity = self.property(node, "Accessible", "AccessibleId")
        return [identity, node.role, self.bounds(node)]

    def video(self, target, color):
        if target == 1.5:
            self.slider("position", target, write=True)
        slider = self.slider("position", target)
        w, h = self.canvas
        area = (w // 2 - 64, h // 2 - 64, 128, 128)

        def sample():
            self.guard(slider)
            points = ((i, j) for i in range(16, 128, 32) for j in range(16, 128, 32))
            return plate_counts(read_pixels(self.display, area, points), color)

        counts = self.wait("paused " + color + " frame", sample)
        self.guard(slider)
        self.control("transport", "播放")
        return [self.property(slider, "Value", "CurrentValue"), *counts]

    def photo(self, item, mode, old=None):
        filename = {2: "a.png", 3: "b.png"}[item]
        status = self.control("input-status", f"{item}/3  已选媒体  {filename}", ax.STATUS)
        image = self.special("photo-image", "图片，480 × 2400 像素", gallery["IMAGE"])
        if old:
            require(old.path not in self.guard(image).nodes, "stale photo still mounted")
            ax.require_retired(lambda: self.property(old, "Accessible", "Name"))
        stage = self.bounds(image)
        self.special(*gallery["FIT"], gallery["TOGGLE"], pressed=mode == "fit")
        self.special(*gallery["ACTUAL"], gallery["TOGGLE"], pressed=mode == "actual")
        ratio = {"fit": (stage[3] - stage[1]) / 2400, "actual": 1., "zoom": 2 ** 0.25}[mode]
        label = self.control("photo-scale", f"缩放比例 {ratio:.0%}", ax.STATUS)
        w, h = self.canvas

        def sample():
            self.guard(image)
            rows = (read_pixels(self.display, (0, y, w, 1), ((x, 0) for x in range(2, w, 4)))
                    for y in range(h // 4, 3 * h // 4, 16))
            result = visible_band(rows)
            if (result and result[0] == ("green" if item == 3 else "magenta")
                    and abs(result[1] - 480 * ratio) <= 8):
                return result

        color, width = self.wait("photo band after " + mode, sample)
        self.guard(label)
        self.guard(status)
        require(self.bounds(image) == stage, "photo layout moved during sampling")
        return [int(status.name.split("/")[0]), int(label.name.split()[-1][:-1]), color, width], image, stage

    def collect(self, session):
        self.canvas, screen = client(self.display, session, self.player.pid)
        paused = self.pause()
        self.key("Tab")
        focus = [self.focused_box(self.focused(*ax.PLAY))]
        video = [self.video(1.5, "red")]
        self.key(ax.CTRL, "g")
        field = self.focused("seek-field", "跳转时间", ax.ENTRY, dialog="跳转到指定时间")
        focus.append(self.focused_box(field))
        self.key("8")
        self.text(field, "8")
        self.key("Return")
        focus.append(self.focused_box(self.focused(*ax.PLAY)))
        self.retired(field)
        video.append(self.video(8, "blue"))
        self.key("Page_Down")
        fit, first, stage = self.photo(2, "fit")
        self.retired(paused)
        self.grab(*gallery["OUT"])
        self.key("Tab")
        zoom = self.focused(*gallery["ZOOM"])
        focus.append(self.focused_box(zoom))
        for name in ("FIT", "ACTUAL"):
            self.key("Tab")
            node = self.special(*gallery[name], gallery["TOGGLE"], pressed=name == "FIT", focus=True)
            focus.append(self.focused_box(node))
        self.key("Return")
        photos = [fit]
        for mode, action, item in (("actual", None, 2), ("zoom", "click", 2),
                                   ("fit", "Page_Down", 3), ("fit", "Page_Up", 2)):
            if action == "click":
                current = self.control(*gallery["ZOOM"])
                require(current.path == zoom.path, "zoom identity changed")
                self.click(current)
            elif action:
                self.key(action)
            row, image, bounds = self.photo(item, mode, first if mode == "fit" else None)
            require(bounds == stage and (mode == "fit" or first.path == image.path),
                    "photo identity or geometry changed unexpectedly")
            first = image
            photos.append(row)
        require(client(self.display, session, self.player.pid) == (self.canvas, screen),
                "private client changed")
        self.shutdown()
        return dict(sample_surface_px=list(self.canvas), screen_rect=screen, focus=focus,
                    video=video, photos=photos, photo_stage=stage)


def inventory_at(root, session, env):
    # Let the existing inventory read this child's session, never the login
    # display. Incomplete inventory can be recorded but cannot be compared.
    result = subprocess.run(
        [sys.executable, "-B", PROBES / "platform/run.py", "--target", session],
        cwd=root, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=60,
    )
    require(result.returncode in (0, 1), "inventory unavailable")
    data = platform["verify"](json.loads(result.stdout, object_pairs_hook=platform["unique"]))
    require(data["target"] == session and result.returncode == int(not platform["complete"](data)),
            "unrelated platform inventory")
    return data


def capture(binary, session):
    require(sys.platform == "linux" and session in SESSIONS, "Linux session required")
    binary = binary.resolve(strict=True)
    before = perf.digest(binary)
    with tempfile.TemporaryDirectory(prefix="iris-baseline-", dir="/tmp") as folder:
        root = Path(folder).resolve()
        clip, first, second = paths = [root / name for name in ("clip.y4m", "a.png", "b.png")]
        native.write_clip(clip)
        make_strip(first, False)
        make_strip(second, True)
        inputs = [perf.digest(path) for path in paths]
        require(inputs[0] == seek.CLIP_SHA256, "wrong generated clip")
        with linux.desktop(root, session) as (display, env):
            override = os.environ.get("MPV_LIB_DIR")
            env = native.linux_player_environment(binary, env, override)
            inventory = inventory_at(root, session, dict(env, MPV_LIB_DIR=override) if override else env)
            nonce = secrets.token_hex(8)
            probe = subprocess.run(
                [binary, "--probe-video", clip], cwd=root, stdin=subprocess.DEVNULL,
                env=dict(env, IRIS_PROBE_OUTPUT="seek:" + nonce + ":0"), timeout=35,
                capture_output=True, encoding="utf-8", errors="replace",
            )
            trial = seek.read_trial(session, nonce, 0, probe.returncode, probe.stdout, probe.stderr, root)
            # The geometry trial has closed. Normal startup must create a
            # distinct temporary profile and expose a PID-bound AT-SPI tree.
            address = ax.accessibility_address(env["DBUS_SESSION_BUS_ADDRESS"])
            with closing(linux.Bus(address)) as bus, linux.child([binary, "--", *paths], root, env) as player:
                ui = Probe(player, display, bus)
                profiles = list(root.glob("iris-next-dev-*"))
                require(len(profiles) == 1 and (profiles[0] / "session.lock").is_file(),
                        "missing isolated profile")
                observations = ui.collect(session)
            require(not any(root.glob("iris-next-dev-*")), "unreleased profile")
        require(inputs == [perf.digest(path) for path in paths] and before == perf.digest(binary)
                and source_state(ROOT) == (inventory["commit"], inventory["dirty"]),
                "source, binary or fixture changed")
        return record(inventory, before, inputs, trial, observations)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    commands = parser.add_subparsers(dest="action", required=True)
    take = commands.add_parser("capture", allow_abbrev=False)
    take.add_argument("--bin", type=Path, required=True)
    take.add_argument("--session", choices=SESSIONS, required=True)
    take.add_argument("--output", type=Path, required=True, help="new JSON file outside the checkout")
    diff = commands.add_parser("compare", allow_abbrev=False)
    diff.add_argument("reference", type=Path)
    diff.add_argument("candidate", type=Path)
    args = parser.parse_args(argv)
    try:
        if args.action == "capture":
            require(not args.output.resolve().is_relative_to(ROOT) and not args.output.exists()
                    and not args.output.is_symlink(), "expected a new external sample")
            sample = capture(args.bin, args.session)
            save(args.output, sample)
            complete = platform["complete"](sample["inventory"])
            print(json.dumps(dict(decision=PENDING, session=args.session, inventory_complete=complete,
                                  receipt_sha256=sample["receipt_sha256"])))
            return 0 if complete else 2
        result = compare(load(args.reference), load(args.candidate))
        print(json.dumps(result, sort_keys=True))
        return int(bool(result["changes"]))
    except InvalidSample as error:
        print(f"Linux sample rejected ({error}). Review remains pending.", file=sys.stderr)
        return 2
    except (OSError, RuntimeError, KeyError, TypeError, ValueError, AttributeError, IndexError,
            OverflowError, subprocess.SubprocessError):
        print("Linux sample unavailable, invalid or incomparable. Review remains pending.", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
