#!/usr/bin/env python3
"""Photo edge-case checks for Iris, driven over the IRIS_CONTROL local stream.

Starts its own devtools Iris instance with a private Unix socket (macOS) or
named pipe (Windows) and settings file; existing user windows are never touched.
Run scripts/make-photo-test-media.sh first; the media goes to test-media/photo.

usage: python3 scripts/photo-harness.py [--repo DIR] [--bin PATH] OUTDIR TEST...
tests:
  probe  open one JPEG, print state and a few mpv properties
  exif   JPEG orientation 1/3/6/8 and a HEIC with orientation 6
  heic   small HEIC and a 48 MP grid HEIC
  icc    untagged / sRGB / P3 / Adobe RGB swatches (analyse with icc-report.py)
  huge   images past the 8192 px scaling threshold, with RSS before/after
  flip   ~48 MP JPEG and HEIC flip latency (key right), plus a 10-press burst

Writes OUTDIR/results.json (one JSON line appended per run), snapshots
OUTDIR/<test>-<file>.png and Iris's stderr in OUTDIR/iris-stderr.log.
Latency is measured until mpv reports video-params for the new file; texture
upload and presentation are not included.
"""
import argparse, json, os, queue, re, runpy, subprocess, sys, tempfile, threading, time
from pathlib import Path

_SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
ControlClient = runpy.run_path(os.path.join(_SCRIPT_DIR, "control-client.py"))["ControlClient"]
_sample_process_metrics = runpy.run_path(os.path.join(_SCRIPT_DIR, "benchmark-plugin-v2.py"))["sample_process_metrics"]

_ap = argparse.ArgumentParser(description="Photo edge-case checks for Iris.")
_ap.add_argument("--repo", default=os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
                 help="repository root (default: the parent of scripts/)")
_ap.add_argument("--bin", help="Iris debug/devtools binary (default: REPO/target/release/iris[.exe])")
_ap.add_argument("outdir")
_ap.add_argument("tests", nargs="+", choices=["probe", "exif", "heic", "icc", "huge", "flip"])
_args = _ap.parse_args()

REPO, OUT = _args.repo, os.path.abspath(_args.outdir)
TESTS = _args.tests
BIN = os.path.abspath(_args.bin or os.path.join(REPO, "target", "release",
                                              "iris.exe" if os.name == "nt" else "iris"))
MEDIA = os.path.abspath(os.path.join(REPO, "test-media/photo"))
if not os.path.isfile(BIN):
    sys.exit(f"no Iris binary at {BIN}; run `cargo build --release --features devtools` first")
if not os.path.isdir(MEDIA):
    sys.exit(f"no test media at {MEDIA}; run scripts/make-photo-test-media.sh first")
os.makedirs(OUT, exist_ok=True)


def normalized_media_path(path):
    path = os.path.normcase(os.path.normpath(path))
    if sys.platform == "darwin" and os.path.isabs(path):
        return os.path.realpath(path)
    if os.name == "nt":
        if path.startswith("\\\\?\\unc\\"):
            path = "\\\\" + path[8:]
        elif path.startswith("\\\\?\\"):
            path = path[4:]
    return path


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
                "IRIS_PLUGINS",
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

    def get(self, prop):
        self.send(f"get {prop}")
        t, line = self.wait_for(f"[iris/control] get {prop} ")
        m = re.match(rf"\[iris/control\] get {re.escape(prop)} = (.*)$", line)
        return (m.group(1) if m else None), t

    def state(self):
        self.send("state")
        return self.wait_for("[iris/control] state")[1]

    def snap(self, path):
        self.send(f"snap {path}")
        _, line = self.wait_for("[iris/control] snap")
        return line.endswith("ok")

    def open_and_wait(self, path, timeout=30):
        """Opens a file; returns seconds until mpv reports video params for it."""
        self.mpv_msgs.clear()
        t0 = time.perf_counter()
        self.send(f"open {path}")
        end = t0 + timeout
        while time.perf_counter() < end:
            p, _ = self.get("path")
            if p is not None and normalized_media_path(p) == normalized_media_path(path):
                w, t = self.get("video-params/w")
                if w is not None:
                    return t - t0
            time.sleep(0.002)
        return None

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


def video_rect(state_line):
    m = re.search(r"video_rect=Some\((.*?)\) dock=", state_line)
    if not m:
        return None
    nums = [float(x) for x in re.findall(r"-?\d+(?:\.\d+)?", m.group(1))]
    return nums[:4]  # x, y, w, h in window points


def window_width(state_line):
    m = re.search(r"win=\((-?\d+(?:\.\d+)?),", state_line)
    if m:
        return float(m.group(1))
    # Fallback to docked full-width bar bounds when present.
    m = re.search(r"dir=false .*? dock=Some\(\(0(?:\.0+)?,\s*-?\d+(?:\.\d+)?,\s*(\d+(?:\.\d+)?)", state_line)
    return float(m.group(1)) if m else None


def props(iris, names):
    return {n: iris.get(n)[0] for n in names}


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


def pattern_snapshot(iris, path, matches, *, rotation=0, size=None):
    """Wait for output metadata and pixels inside the picture, excluding all window chrome."""
    deadline = time.monotonic() + 30
    colors = {}
    while True:
        state = iris.state()
        rect, width = video_rect(state), window_width(state)
        if (rect and width and (size is None or f"video={size} " in state)
                and iris.get("video-out-params/rotate")[0] == str(rotation)):
            if not iris.snap(path):
                raise RuntimeError(f"Cannot capture {path}")
            image = load_image(Path(path))
            x, y, w, h = rect
            scale = image.width / width
            # Stay inside both landscape and portrait fixtures.
            delta = min(w, h) / 6
            for angle, dx, dy in [(0, -1, -1), (90, 1, -1), (180, 1, 1), (270, -1, 1)]:
                px = int((x + w / 2 + dx * delta) * scale)
                py = int((y + h / 2 + dy * delta) * scale)
                start = (py * image.width + px) * 3
                colors[angle] = tuple(image.rgb[start:start + 3])
            if matches(colors):
                return rect, colors
        if time.monotonic() >= deadline:
            raise RuntimeError(f"Could not verify {path}, observed quadrants {colors}, last state {state}")
        time.sleep(0.03)


results = {}
iris = Iris()

try:
    time.sleep(1.0)
    iris.send("resize 1440 900")
    time.sleep(0.5)

    if "probe" in TESTS:
        print(iris.state())
        f = os.path.join(MEDIA, "exif/exif-o1.jpg")
        print("load", iris.open_and_wait(f))
        time.sleep(0.4)
        print(iris.state())
        print(iris.snap(os.path.join(OUT, "probe.png")))
        print(props(iris, ["current-vo", "video-params", "video-out-params", "gpu-api", "vo-configured"]))

    if "exif" in TESTS or "heic" in TESTS:
        load_image = runpy.run_path(os.path.join(_SCRIPT_DIR, "plugin-ui-harness.py"))["load_image_rgb"]

    if "exif" in TESTS:
        r = {}
        for name, angle in [("exif-o1.jpg", 0), ("exif-o3.jpg", 180), ("exif-o6.jpg", 90),
                            ("exif-o8.jpg", 270), ("heic-o6.heic", 90)]:
            f = os.path.join(MEDIA, "exif", name)
            load = iris.open_and_wait(f)
            if load is None:
                raise RuntimeError(f"Could not load EXIF fixture {f}")
            snap = os.path.join(OUT, f"exif-{name}.png")
            rect, quadrants = pattern_snapshot(
                iris, snap, lambda colors: orientation_matches(colors, angle), rotation=angle)
            r[name] = dict(load=load, rect=rect, snap=snap, quadrants=quadrants,
                           **props(iris, ["video-params/rotate", "video-params/w", "video-params/h",
                                          "video-out-params/rotate", "video-out-params/dw", "video-out-params/dh"]),
                           mpv=list(iris.mpv_msgs))
        results["exif"] = r

    if "heic" in TESTS:
        r = {}
        previous = None
        for name, size in [("heic-small-1000x750.heic", (1000, 750)), ("heic-48mp-8064x6048.heic", (8064, 6048))]:
            f = os.path.join(MEDIA, "heic", name)
            load = iris.open_and_wait(f)
            if load is None:
                raise RuntimeError(f"Could not load HEIC fixture {f}")
            snap = os.path.join(OUT, f"heic-{name}.png")
            rect, previous = pattern_snapshot(
                iris, snap, lambda colors: color_bars_changed(colors, previous), size=size)
            r[name] = dict(load=load, rect=rect, snap=snap, quadrants=previous,
                           **props(iris, ["video-params/w", "video-params/h", "video-params/pixelformat",
                                          "hwdec-current", "estimated-frame-count"]),
                           mpv=list(iris.mpv_msgs))
        results["heic"] = r

    if "icc" in TESTS:
        r = {}
        for name in sorted(os.listdir(os.path.join(MEDIA, "icc"))):
            if os.path.splitext(name)[1].lower() not in {".png", ".jpg", ".jpeg", ".webp"}:
                continue
            f = os.path.join(MEDIA, "icc", name)
            load = iris.open_and_wait(f)
            time.sleep(0.4)
            st = iris.state()
            snap = os.path.join(OUT, f"icc-{name}.png")
            if load is None or not iris.snap(snap):
                raise RuntimeError(f"Could not load or capture ICC fixture {f}")
            r[name] = dict(load=load, rect=video_rect(st), window_width=window_width(st), snap=snap, source=f,
                           **props(iris, ["video-params/primaries", "video-params/gamma",
                                          "video-params/colormatrix"]),
                           mpv=list(iris.mpv_msgs))
        if not r:
            raise RuntimeError("No ICC fixtures found")
        results["icc"] = r

    if "huge" in TESTS:
        r = {}
        for name in ["huge-20000x3000.png", "huge-4000x40000.png", "huge-12000x12000.jpg"]:
            f = os.path.join(MEDIA, "huge", name)
            before = iris.rss_mb()
            load = iris.open_and_wait(f, timeout=60)
            time.sleep(1.0)
            st = iris.state()
            snap = os.path.join(OUT, f"huge-{name}.png")
            if load is None or not iris.snap(snap):
                raise RuntimeError(f"Could not load or capture large fixture {f}")
            r[name] = dict(load=load, rect=video_rect(st), snap=snap, rss_before=before,
                           rss_after=iris.rss_mb(),
                           **props(iris, ["video-params/w", "video-params/h", "video-out-params/dw",
                                          "video-out-params/dh"]),
                           mpv=list(iris.mpv_msgs))
        results["huge"] = r

    if "flip" in TESTS:
        r = {}
        for folder, ext in [("flip-jpg", "jpg"), ("flip-heic", "heic")]:
            files = sorted(os.listdir(os.path.join(MEDIA, folder)))
            first = os.path.join(MEDIA, folder, files[0])
            first_load = iris.open_and_wait(first, timeout=60)
            time.sleep(0.5)
            iris.mpv_msgs.clear()
            lat = []
            for name in files[1:]:
                want = re.search(r"-w(\d+)\.", name).group(1)
                t0 = time.perf_counter()
                iris.send("key right")
                while True:
                    w, t = iris.get("video-params/w")
                    if w == want:
                        lat.append(round((t - t0) * 1000))
                        break
                    if time.perf_counter() - t0 > 30:
                        lat.append(None)
                        break
                time.sleep(0.3)
            # Burst: 10 presses 50 ms apart from the last image back to the first ones.
            iris.send("key left")
            time.sleep(1.5)
            target = files[-2 - 10] if len(files) > 12 else files[0]
            want = re.search(r"-w(\d+)\.", target).group(1)
            t0 = time.perf_counter()
            for _ in range(10):
                iris.send("key left")
                time.sleep(0.05)
            burst = None
            while time.perf_counter() - t0 < 60:
                w, t = iris.get("video-params/w")
                if w == want:
                    burst = round((t - t0) * 1000)
                    break
            r[folder] = dict(first_load=first_load, latencies_ms=lat, burst_10_ms=burst,
                             rss=iris.rss_mb(), mpv=list(iris.mpv_msgs)[:20])
        results["flip"] = r
finally:
    iris.quit()

with open(os.path.join(OUT, "results.json"), "a", encoding="utf-8", newline="\n") as fh:
    fh.write(json.dumps(results, ensure_ascii=False) + "\n")
print(json.dumps(results, ensure_ascii=False, indent=1))
