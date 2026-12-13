#!/usr/bin/env python3
"""Photo edge-case checks for Iris, driven over the IRIS_CONTROL local stream.

Starts its own devtools Iris instance with a private Unix socket (macOS) or
named pipe (Windows) and settings file; existing user windows are never touched.
Run scripts/make-photo-test-media.sh first, except for the self-contained transforms test.

usage: python3 scripts/photo-harness.py [--repo DIR] [--bin PATH] OUTDIR TEST...
tests:
  probe  verify a rendered JPEG and report the player state and mpv properties
  exif   JPEG orientation 1/3/6/8 and a HEIC with orientation 6
  transforms   EXIF 1-8, mirror and rotate in JPEG, PNG, WebP and TIFF (requires Pillow)
  heic   small HEIC and a 48 MP grid HEIC
  icc    check swatch changes (measure profile accuracy with icc-report.py)
  huge   check fitted grid and corner marker after scaling, with RSS before/after
  flip   ~48 MP JPEG and HEIC flip latency (key right), plus a 10-press burst
  ui-flip  UI reply times and cached readiness for single steps and a 10-press burst

Writes OUTDIR/results.json (one JSON line appended per run), snapshots
OUTDIR/<test>-<file>.png and Iris's stderr in OUTDIR/iris-stderr.log.
flip checks committed renderer identity and size. ui-flip polls only the UI cache
until it reports the target ready. Neither measures screen presentation.
"""
import argparse, json, os, queue, re, runpy, subprocess, sys, tempfile, threading, time
from pathlib import Path

from photo_frames import (
    huge_matches, huge_samples, icc_fixtures, icc_hashes, icc_matches, icc_samples,
    interaction, layout_matches, measure_flip, measure_ui_flip, quadrants, transform_fixtures, transform_steps,
    video_rect, wait_for_photo, window_width,
)

_SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
ControlClient = runpy.run_path(os.path.join(_SCRIPT_DIR, "control-client.py"))["ControlClient"]
_sample_process_metrics = runpy.run_path(os.path.join(_SCRIPT_DIR, "benchmark-plugin-v2.py"))["sample_process_metrics"]

_ap = argparse.ArgumentParser(description="Photo edge-case checks for Iris.")
_ap.add_argument("--repo", default=os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
                 help="repository root (default: the parent of scripts/)")
_ap.add_argument("--bin", help="Iris debug/devtools binary (default: REPO/target/release/iris[.exe])")
_ap.add_argument("outdir")
_ap.add_argument("tests", nargs="+", choices=["probe", "exif", "transforms", "heic", "icc", "huge", "flip", "ui-flip"])
_args = _ap.parse_args()

REPO, OUT = _args.repo, os.path.abspath(_args.outdir)
TESTS = _args.tests
BIN = os.path.abspath(_args.bin or os.path.join(REPO, "target", "release",
                                              "iris.exe" if os.name == "nt" else "iris"))
MEDIA = os.path.abspath(os.path.join(REPO, "test-media/photo"))
if not os.path.isfile(BIN):
    sys.exit(f"no Iris binary at {BIN}; run `cargo build --release --features devtools` first")
if set(TESTS) - {"transforms"} and not os.path.isdir(MEDIA):
    sys.exit(f"no test media at {MEDIA}; run scripts/make-photo-test-media.sh first")
os.makedirs(OUT, exist_ok=True)


class Iris:
    def __init__(self):
        self.private = tempfile.TemporaryDirectory(prefix="iris-photo-",
                                                   dir="/tmp" if sys.platform == "darwin" else None)
        self.endpoint = (r"\\.\pipe\iris-" + os.path.basename(self.private.name)
                         if os.name == "nt" else os.path.join(self.private.name, "control.sock"))
        self.control = None
        self.proc = None
        self.reader = None
        self.lines = queue.Queue()
        self.mpv_msgs = []
        self.log = None
        try:
            self.log = open(os.path.join(OUT, "iris-stderr.log"), "a", encoding="utf-8", newline="\n")
            env = dict(os.environ, IRIS_CONTROL=self.endpoint,
                       IRIS_SETTINGS=os.path.join(self.private.name, "settings.conf"))
            env.update(IRIS_LOG_DIR=os.path.join(self.private.name, "logs"),
                       IRIS_PLUGINS_V2=os.path.join(self.private.name, "plugins-v2"),
                       IRIS_TEST_VAULT=os.path.join(self.private.name, "vault.json"))
            for stale_var in (
                "IRIS_LOG",
                "IRIS_KEYMAP",
                "IRIS_PRESETS",
                "IRIS_EVENTS_LOG",
                "GPUI_DISABLE_DIRECT_COMPOSITION",
            ):
                env.pop(stale_var, None)
            self.proc = subprocess.Popen([BIN], env=env, stderr=subprocess.PIPE,
                                         text=True, encoding="utf-8", errors="replace", bufsize=1)
            self.reader = threading.Thread(target=self._read, daemon=True)
            self.reader.start()
            self.control = ControlClient(self.endpoint, timeout=15, process=self.proc)
        except BaseException:
            self.quit()
            raise

    def _read(self):
        try:
            for line in self.proc.stderr:
                t = time.perf_counter()
                self.log.write(f"{t:.4f} {line}")
                self.log.flush()
                if line.startswith("[mpv/") or re.search(r"\b(?:WARN|ERROR)\s+iris::mpv(?:\s|\])", line):
                    self.mpv_msgs.append(line.strip())
                self.lines.put((t, line.rstrip("\n")))
        finally:
            self.proc.stderr.close()
            self.log.close()

    def send(self, cmd):
        self.control.send(cmd)

    def wait_for(self, prefix, timeout=20):
        end = time.perf_counter() + timeout
        while True:
            left = end - time.perf_counter()
            if left <= 0:
                raise TimeoutError(prefix)
            try:
                t, line = self.lines.get(timeout=left)
            except queue.Empty:
                raise TimeoutError(prefix)
            if line.startswith(prefix):
                return t, line

    def get_prop(self, prop):
        self.send(f"get {prop}")
        _, line = self.wait_for(f"[iris/control] get {prop} ")
        m = re.match(rf"\[iris/control\] get {re.escape(prop)} = (.*)$", line)
        return m.group(1) if m else None

    def state(self):
        self.send("state")
        return self.wait_for("[iris/control] state")[1]

    def snap(self, path):
        self.send(f"snap {path}")
        _, line = self.wait_for("[iris/control] snap")
        return line.endswith("ok")

    def open_and_wait(self, path, timeout=30, width=None):
        """Opens a file; returns seconds until the renderer confirms identity and dimensions."""
        self.mpv_msgs.clear()
        t0 = time.perf_counter()
        self.send(f"open {path}")
        return wait_for_photo(self, path, t0, timeout, width)

    def rss_mb(self):
        ws, _, _ = _sample_process_metrics(self.proc)
        return ws / (1024 * 1024) if ws is not None else None

    def quit(self):
        try:
            if self.proc is not None and self.proc.poll() is None:
                try:
                    if self.control is not None:
                        self.send("quit")
                        self.proc.wait(timeout=5)
                    else:
                        self.proc.kill()
                        self.proc.wait(timeout=5)
                except (OSError, subprocess.TimeoutExpired):
                    self.proc.kill()
                    self.proc.wait(timeout=5)
        finally:
            if self.control is not None:
                self.control.close()
            if self.reader is not None:
                self.reader.join(timeout=5)
            elif self.log is not None:
                self.log.close()
            if self.endpoint and os.name != "nt":
                try:
                    os.unlink(self.endpoint)
                except FileNotFoundError:
                    pass
            self.private.cleanup()


def props(iris, names):
    frame = interaction(iris)
    if frame["photo_native"]:
        return dict(renderer="native", source_size=frame["photo_source_size"], output_size=frame["photo_output_size"])
    return dict(renderer="mpv", **{n: iris.get_prop(n) for n in names})


def orientation_matches(colors, angle):
    r, g, b = colors[angle]
    return (r > 150 and r - max(g, b) > 80
            and all(65 < min(rgb) and max(rgb) - min(rgb) < 35
                    for other, rgb in colors.items() if other != angle))


def color_bars_changed(colors, previous):
    # Both HEIC fixtures have testsrc2 color bars, but the 48 MP grid adds noise.
    # The title and even the output size can change before the new image is on screen.
    return (colors != previous and colors[0][1] > 150 and colors[270][1] > 150
            and colors[90][2] > 150 and colors[180][2] > 150
            and colors[0][2] < 140 and colors[90][0] < 140)


def pattern_snapshot(iris, path, matches, *, sample=quadrants, rotation=0, size=None, native_size=None):
    """Wait for output metadata and pixels inside the picture, excluding all window chrome."""
    deadline = time.monotonic() + 30
    colors = {}
    while True:
        state = iris.state()
        rect, width = video_rect(state), window_width(state)
        frame = interaction(iris)
        if frame["photo_native"]:
            # Native decoders have applied EXIF already. Assert oriented source geometry
            # and the actual corner pixels, including after manual mirrors and turns.
            expected = native_size or size
            output_ok = (not frame["photo_upgrading"] and frame["photo_source_size"]
                         and (expected is None or tuple(frame["photo_source_size"]) == expected))
        else:
            output_ok = ((size is None or f"video={size} " in state)
                         and iris.get_prop("video-out-params/rotate") == str(rotation))
        if (frame["media_ready"] and output_ok and rect and len(rect) == 4
                and min(rect[2:]) > 0 and width and width > 0):
            if not iris.snap(path):
                raise RuntimeError(f"Cannot capture {path}")
            image = load_image(Path(path))
            colors = sample(image, rect, width)
            if matches(colors):
                return rect, width, colors
        if time.monotonic() >= deadline:
            raise RuntimeError(f"Could not verify {path}, observed samples {colors}, last state {state}")
        time.sleep(0.03)


def append_results(results):
    with open(os.path.join(OUT, "results.json"), "a", encoding="utf-8", newline="\n") as fh:
        fh.write(json.dumps(results, ensure_ascii=False) + "\n")


results = {}
iris = Iris()

try:
    iris.send("resize 1440 900")
    iris.wait_for("[iris/control] resize ")

    if {"probe", "exif", "transforms", "heic", "icc", "huge"}.intersection(TESTS):
        codec = runpy.run_path(os.path.join(_SCRIPT_DIR, "plugin-ui-harness.py"))
        load_image = codec["load_image_rgb"]

    if "probe" in TESTS:
        f = os.path.join(MEDIA, "exif/exif-o1.jpg")
        load = iris.open_and_wait(f, width=3000)
        if load is None:
            raise RuntimeError(f"Could not load probe fixture {f}")
        snap = os.path.join(OUT, "probe.png")
        rect, width, colors = pattern_snapshot(
            iris, snap, lambda colors: orientation_matches(colors, 0), size=(3000, 2000))
        results["probe"] = dict(
            load=load, state=iris.state(), rect=rect, window_width=width, snap=snap, quadrants=colors,
            **props(iris, ["current-vo", "video-params", "video-out-params", "gpu-api", "vo-configured"]))

    if "exif" in TESTS:
        r = {}
        for name, angle in [("exif-o1.jpg", 0), ("exif-o3.jpg", 180), ("exif-o6.jpg", 90),
                            ("exif-o8.jpg", 270), ("heic-o6.heic", 90)]:
            f = os.path.join(MEDIA, "exif", name)
            load = iris.open_and_wait(f)
            if load is None:
                raise RuntimeError(f"Could not load EXIF fixture {f}")
            snap = os.path.join(OUT, f"exif-{name}.png")
            rect, _, colors = pattern_snapshot(
                iris, snap, lambda colors: orientation_matches(colors, angle), rotation=angle,
                native_size=(2000, 3000) if angle % 180 else (3000, 2000))
            r[name] = dict(load=load, rect=rect, snap=snap, quadrants=colors,
                           **props(iris, ["video-params/rotate", "video-params/w", "video-params/h",
                                          "video-out-params/rotate", "video-out-params/dw", "video-out-params/dh"]),
                           mpv=list(iris.mpv_msgs))
        results["exif"] = r

    if "transforms" in TESTS:
        r = {}
        iris.send("focus-window 0")
        iris.wait_for("[iris/control] focus-window 0 ok")
        for path, orientation in transform_fixtures(Path(iris.private.name)):
            if iris.open_and_wait(path) is None:
                raise RuntimeError(f"Could not load orientation fixture {path}")
            for stroke, layout, rotation in transform_steps(orientation):
                if stroke:
                    iris.send(f"key {stroke}")
                    if not iris.wait_for(f"[iris/control] key {stroke} ")[1].endswith("handled=true"):
                        raise RuntimeError(f"Unhandled key {stroke} for {path.name}")
                case = f"{path.name}-{stroke or 'open'}"
                snap = os.path.join(OUT, f"transforms-{case}.png")
                rect, width, samples = pattern_snapshot(
                    iris, snap, lambda colors: layout_matches(colors, layout), rotation=rotation,
                    native_size=(768, 1152) if orientation >= 5 else (1152, 768))
                r[case] = dict(rect=rect, window_width=width, snap=snap, quadrants=samples,
                               layout=layout, rotation=rotation, **props(iris, ["vf"]))
        results["transforms"] = r

    if "heic" in TESTS:
        r = {}
        previous = None
        for name, size in [("heic-small-1000x750.heic", (1000, 750)), ("heic-48mp-8064x6048.heic", (8064, 6048))]:
            f = os.path.join(MEDIA, "heic", name)
            load = iris.open_and_wait(f)
            if load is None:
                raise RuntimeError(f"Could not load HEIC fixture {f}")
            snap = os.path.join(OUT, f"heic-{name}.png")
            rect, _, previous = pattern_snapshot(
                iris, snap, lambda colors: color_bars_changed(colors, previous), size=size)
            r[name] = dict(load=load, rect=rect, snap=snap, quadrants=previous,
                           **props(iris, ["video-params/w", "video-params/h", "video-params/pixelformat",
                                          "hwdec-current", "estimated-frame-count"]),
                           mpv=list(iris.mpv_msgs))
        results["heic"] = r

    if "icc" in TESTS:
        r = {}
        folder = Path(MEDIA) / "icc"
        private = Path(iris.private.name)
        for f in icc_fixtures(folder, private, codec["encode_rgb_png"]):
            name = f.name
            load = iris.open_and_wait(f, width=600)
            if load is None:
                raise RuntimeError(f"Could not load ICC fixture {f}")
            snap = os.path.join(OUT if f.parent == folder else private, f"icc-{name}.png")
            rect, width, colors = pattern_snapshot(
                iris, snap, lambda colors: icc_matches(colors, name), sample=icc_samples, size=(600, 400))
            if f.parent != folder:
                continue
            r[name] = dict(load=load, rect=rect, window_width=width, snap=snap, source=str(f),
                           samples=colors, **icc_hashes(f, snap),
                           **props(iris, ["video-params/primaries", "video-params/gamma",
                                          "video-params/colormatrix"]),
                           mpv=list(iris.mpv_msgs))
        results["icc"] = r

    if "huge" in TESTS:
        r = {}
        for w, h, ext in [(20000, 3000, "png"), (4000, 40000, "png"), (12000, 12000, "jpg")]:
            name = f"huge-{w}x{h}.{ext}"
            f = os.path.join(MEDIA, "huge", name)
            before = iris.rss_mb()
            load = iris.open_and_wait(f, timeout=60, width=w)
            if load is None:
                raise RuntimeError(f"Could not load large fixture {f}")
            snap = os.path.join(OUT, f"huge-{name}.png")
            rect, width, samples = pattern_snapshot(
                iris, snap, huge_matches,
                sample=lambda image, rect, width: huge_samples(image, rect, width, (w, h)))
            r[name] = dict(load=load, rect=rect, window_width=width, snap=snap, samples=samples,
                           rss_before=before, rss_after=iris.rss_mb(),
                           **props(iris, ["video-params/w", "video-params/h", "video-out-params/dw",
                                          "video-out-params/dh"]),
                           mpv=list(iris.mpv_msgs))
        results["huge"] = r

    for name, measure in [("flip", measure_flip), ("ui-flip", measure_ui_flip)]:
        if name in TESTS:
            results[name] = {folder: measure(iris, Path(MEDIA) / folder, ext)
                             for folder, ext in [("flip-jpg", "jpg"), ("flip-heic", "heic")]}
except (Exception, KeyboardInterrupt):
    if "icc" in TESTS:
        # Never analyse the previous run with partially replaced screenshots.
        append_results({"icc": results.get("icc")})
    raise
finally:
    iris.quit()

append_results(results)
print(json.dumps(results, ensure_ascii=False, indent=1))
