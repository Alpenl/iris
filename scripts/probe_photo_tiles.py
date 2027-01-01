"""M3-2k headless, synthetic test only. No renderer or app permission is installed.

Run the ordinary worker first with cargo test --locked -p iris-media
--test photo_tiles -- --nocapture --test-threads=1. Then run this file
directly. Both use the same BMP and 30 exact source rectangles. The first
timer here includes isolation and one region, not a full-frame overview.
Device changes are simulated. Neither timer measures a visible frame.
"""
from contextlib import contextmanager
from dataclasses import dataclass
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

if __package__:
    from . import test_component_probe as sandbox
else:
    import test_component_probe as sandbox

if sys.platform == "win32":
    import ctypes
    import msvcrt
    from ctypes.wintypes import BOOL, DWORD, HANDLE, LPVOID

    class BasicInfo(ctypes.Structure):
        _fields_ = [("creation", ctypes.c_int64), ("access", ctypes.c_int64),
                    ("write", ctypes.c_int64), ("change", ctypes.c_int64), ("attributes", DWORD)]

    file_info = sandbox.windows.bind(sandbox.windows.KERNEL, "GetFileInformationByHandleEx",
                                     BOOL, HANDLE, ctypes.c_int, LPVOID, DWORD)


FIXTURES = sandbox.ROOT / "tests/probes/photo_tiles"
WIDTH, HEIGHT = 16_384, 256
HEADER = struct.Struct("<QIHHB")
TILE_BYTES = 256 * 128 * 4


def micros():
    return time.perf_counter_ns() // 1000


def resident(pid):
    # One POSIX sample of our own process or the child waiting for its
    # acknowledgement. This is neither peak RSS nor GPU memory.
    if pid is None or os.name != "posix" or not Path("/bin/ps").is_file():
        return None
    result = subprocess.run(["/bin/ps", "-p", str(pid), "-o", "rss="],
                            capture_output=True, timeout=3, check=True)
    return int(result.stdout) * 1024


def stamp(file):
    st = os.fstat(file.fileno())
    if not os.path.samestat(st, os.stat(file.name, follow_symlinks=False)):
        raise PermissionError("source object replaced")
    if sys.platform == "win32":
        # Windows st_ctime can be birth time. Use the same FileBasicInfo
        # ChangeTime witness as iris-base on the already-open file.
        info = BasicInfo()
        if not file_info(msvcrt.get_osfhandle(file.fileno()), 0, ctypes.byref(info), ctypes.sizeof(info)):
            raise ctypes.WinError(ctypes.get_last_error())
        changed = info.change
    else:
        changed = st.st_ctime_ns
    return st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, changed


@dataclass(frozen=True)
class Tile:
    serial: int
    device: int
    x: int
    y: int
    w: int
    h: int
    scale: int

    @property
    def size(self):
        return self.w * self.h * self.scale**2 * 4

    def header(self):
        return HEADER.pack(self.serial, self.device, self.w, self.h, self.scale)


class View:
    """The parent owns one open synthetic file and at most two unreturned tiles."""
    def __init__(self, source, child, budget, revision):
        self.source, self.child, self.budget = source, child, budget
        self.revision = revision
        self.check()
        self.serial = self.sent = self.dropped = self.peak = self.returned = self.reclaimed = 0
        self.device, self.available = 1, True
        self.pending, self.held = None, {}

    def reset_device(self, available):
        self.device += 1
        self.available = available

    def check(self):
        if self.source.closed or self.revision != stamp(self.source):
            raise PermissionError("source grant closed or changed")

    def row(self, index):
        self.check()
        t = self.pending
        self.source.seek(54 + ((HEIGHT - 1 - t.y - index) * WIDTH + t.x) * 3)
        row = self.source.read(3 * t.w)
        if len(row) != 3 * t.w:
            raise EOFError("short source row")
        self.check()
        self.child.stdin.write(row)
        self.child.stdin.flush()
        self.sent += len(row)

    def expect(self, message):
        self.child.stdin.flush()
        if sandbox.read_pipe(self.child.stdout, len(message)) != message:
            raise ValueError("invalid component response")

    def begin(self, x, y, scale=1):
        self.check()
        if not self.available:
            raise RuntimeError("display unavailable")
        if self.pending or len(self.held) >= 2:
            raise BlockingIOError("return an outstanding frame first")
        if not (0 <= x < WIDTH and 0 <= y < HEIGHT and scale in (1, 2)):
            raise ValueError("invalid viewport")
        t = Tile(self.serial + 1, self.device, x, y, min(256 // scale, WIDTH - x),
                 min(128 // scale, HEIGHT - y), scale)
        charged = t.size + sum(map(len, self.held.values()))
        if charged > self.budget:
            raise MemoryError("no room for the requested detail")
        self.serial, self.peak, self.pending = t.serial, max(self.peak, charged), t
        self.child.stdin.write(t.header())
        self.expect(b"R")
        self.row(0)
        self.expect(b"S")

    def render(self):
        for y in range(1, self.pending.h):
            self.row(y)
            # A stalled reader cannot accumulate a pipe's worth of writes.
            if y % 4 == 0:
                self.expect(b"S")
        self.expect(self.pending.header())

    def receive(self):
        t = self.pending
        pixels = sandbox.read_pipe(self.child.stdout, t.size)
        if len(pixels) != t.size:
            raise EOFError("short tile")
        self.child.stdin.write(b"A")
        self.expect(b"F")
        self.pending = None
        self.check()
        if t.device != self.device or not self.available:
            self.dropped += 1
            return None
        self.held[t] = pixels
        return t

    def fetch(self, x, y, scale=1):
        self.begin(x, y, scale)
        self.render()
        return self.receive()

    def pixels(self, tile):
        self.check()
        if tile.device != self.device or not self.available:
            raise RuntimeError("expired display generation")
        return self.held[tile]

    def release(self, tile):
        del self.held[tile]
        self.returned += 1

    def close(self):
        self.source.close()
        self.reset_device(False)
        if self.child.poll() is None:
            if self.pending:
                self.child.terminate()
            else:
                self.child.stdin.close()
            self.child.wait(timeout=3)
        self.reclaimed += len(self.held) + int(self.pending is not None)
        self.pending = None
        self.held.clear()


class TileProbe(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not sandbox.supported():
            raise PermissionError("no tested native isolation backend")
        home = Path(cls.enterClassContext(tempfile.TemporaryDirectory())).resolve()
        win = sys.platform == "win32"
        for name in ("panorama", "worker"):
            dest = home / (name + ".exe" if win else name)
            subprocess.run(["rustc", "--edition=2024", "-Dwarnings", "-Cstrip=symbols",
                            FIXTURES / (name + ".rs"), "-o", dest], check=True, timeout=60,
                           env=dict(os.environ, RUSTUP_AUTO_INSTALL="0"))
            if name == "panorama":
                # This is the same file whose direct open the OS must deny.
                cls.source = home / "neighbor"
                with cls.source.open("xb") as output:
                    subprocess.run([dest], stdout=output, check=True, timeout=15)
            else:
                cls.worker = dest
        cls.sid = cls.enterClassContext(sandbox.windows.profile(cls.worker)) if win else None
        with sandbox.admitted_worker(cls.worker, "control", sid=cls.sid) as (_, permissions):
            if permissions != (b"AAAA" if win else b"AAA"):
                raise PermissionError("unrestricted comparison did not reach all endpoints")

    @contextmanager
    def view(self, mode="tile", budget=2 * TILE_BYTES):
        with self.source.open("rb", buffering=0) as source:
            revision = stamp(source)
            head = source.read(54)
            self.assertEqual(head[:2], b"BM")
            self.assertEqual(revision[2], 54 + WIDTH * HEIGHT * 3)
            self.assertEqual(struct.unpack_from("<IIIIHHI", head, 10), (54, 40, WIDTH, HEIGHT, 1, 24, 0))
            with sandbox.admitted_worker(self.worker, mode, sid=self.sid) as (child, _):
                view = View(source, child, budget, revision)
                try:
                    yield view
                finally:
                    view.close()
        self.assertIsNotNone(child.returncode)
        self.assertTrue(child.stdout.closed and child.stdin.closed and source.closed)
        self.assertFalse(view.held or view.pending)

    def exact(self, view, tile):
        pixels = view.pixels(tile)
        self.assertEqual(len(pixels), tile.size)
        stride = tile.w * tile.scale * 4
        for row in range(tile.h * tile.scale):
            y = tile.y + row // tile.scale
            expected = b"".join(bytes((255 * (x & 1), y, x >> 6, 255)) * tile.scale
                                for x in range(tile.x, tile.x + tile.w))
            self.assertEqual(pixels[row * stride:(row + 1) * stride], expected)

    def test_pans_and_zoom(self):
        start = micros()
        with self.view() as view:
            times = []
            for step in range(30):
                before = micros()
                tile = view.fetch(12_017 + step * 139, 57 + step)
                after = micros()
                if step == 0:
                    first = after - start
                times.append(after - before)
                self.exact(view, tile)
                view.release(tile)
            self.assertEqual(view.sent, 30 * 256 * 128 * 3)
            self.assertEqual(view.returned, 30)
            self.assertEqual((view.dropped, view.peak), (0, TILE_BYTES))
            ordered = sorted(times)
            print(f"M3-2k headless first_us={first} pan_us={times} source_bytes={view.sent} "
                  f"pan_p50_us={ordered[14]} pan_p95_us={ordered[28]} worst_us={ordered[-1]} "
                  f"output_bytes={view.returned * TILE_BYTES} returned={view.returned} "
                  f"peak_tile_bytes={view.peak} dropped={view.dropped} mismatches=0")
            for x, y in ((7_998, 64), (WIDTH - 7, HEIGHT - 3)):
                tile = view.fetch(x, y, 2)
                self.exact(view, tile)
                view.release(tile)
            stop = micros()
        self.assertEqual(view.child.returncode, 0)
        print(f"M3-2k orderly_shutdown_us={micros() - stop}")

    def test_late_frame_and_retained_buffers_on_display_change_and_loss(self):
        with self.view() as view:
            first = view.fetch(0, 0)
            for available in (True, False):
                view.begin(500, 1)
                view.render()
                if available:
                    print(f"M3-2k host_sample_rss={resident(os.getpid())} "
                          f"worker_sample_rss={resident(getattr(view.child, 'pid', None))}")
                view.reset_device(available)
                self.assertIsNone(view.receive())
                with self.assertRaises(RuntimeError):
                    view.pixels(first)
            with self.assertRaises(RuntimeError):
                view.begin(12, 12)
            start = micros()
            view.reset_device(True)
            current = view.fetch(317, 65, 2)
            recovery = micros() - start
            self.exact(view, current)
            with self.assertRaises(BlockingIOError):
                view.begin(1, 1)
            view.release(first)
            with self.assertRaises(KeyError):
                view.release(first)
            view.release(current)
            self.assertEqual((view.peak, view.dropped, view.returned), (2 * TILE_BYTES, 2, 2))
            print(f"M3-2k simulated_device_recovery_us={recovery} peak_tile_bytes={view.peak} "
                  f"stale_drops={view.dropped} returned={view.returned}")

    def test_low_budget_cancellation_and_revocation(self):
        with self.view(budget=TILE_BYTES - 1) as view:
            with self.assertRaises(MemoryError):
                view.begin(0, 0)
            self.assertEqual(view.sent, 0)
            self.exact(view, view.fetch(WIDTH - 1, HEIGHT - 1))
        self.assertEqual(view.reclaimed, 1)
        with self.view() as view:
            view.begin(0, 0)
            with self.assertRaises(BlockingIOError):
                view.begin(1, 1)
            self.assertEqual(view.sent, 768)
            start = micros()
            view.close()
            self.assertNotEqual(view.child.returncode, 0)
            self.assertEqual(view.reclaimed, 1)
            print(f"M3-2k cancel_after_one_row_us={micros() - start} source_bytes={view.sent}")
            with self.assertRaises(PermissionError):
                view.row(1)
        with self.view() as view:
            view.begin(0, 0)
            view.render()
            view.source.close()
            with self.assertRaises(PermissionError):
                view.receive()
            self.assertFalse(view.held)
        with self.view() as view:
            prior = view.fetch(10, 10)
            view.begin(0, 0, 2)
            view.source.close()
            with self.assertRaises(PermissionError):
                view.render()
            with self.assertRaises(PermissionError):
                view.pixels(prior)
            self.assertEqual(view.sent, 256 * 128 * 3 + 128 * 3)
        self.assertEqual(view.reclaimed, 2)

    def test_invalid_size_reply_identity_and_excess_bytes_never_reach_a_view(self):
        with self.view() as view:
            view.child.stdin.write(HEADER.pack(1, 1, 256, 128, 2))
            view.child.stdin.flush()
            self.assertEqual(sandbox.read_pipe(view.child.stdout, 1), b"")
            self.assertNotEqual(view.child.wait(timeout=3), 0)
            self.assertEqual(view.sent, 0)
        for fault in ("wrong-generation", "extra-byte"):
            with self.subTest(fault=fault), self.view(fault) as view:
                with self.assertRaises(ValueError):
                    view.fetch(0, 0)
                self.assertFalse(view.held)

    def test_same_size_rewrite_during_a_read_cannot_mix_revisions(self):
        with self.view() as view:
            view.begin(0, 0)
            original = self.source.stat()
            read = view.source.read

            def rewrite_then_read(n):
                # Match the next row's length, file object and mtime.
                offset = view.source.tell()
                with self.source.open("r+b", buffering=0) as f:
                    f.seek(offset)
                    old = f.read(3)
                    f.seek(offset)
                    f.write(b"new")
                os.utime(self.source, ns=(original.st_atime_ns, original.st_mtime_ns))
                try:
                    return read(n)
                finally:
                    with self.source.open("r+b", buffering=0) as f:
                        f.seek(offset)
                        f.write(old)
                    os.utime(self.source, ns=(original.st_atime_ns, original.st_mtime_ns))

            with patch.object(view.source, "read", side_effect=rewrite_then_read):
                with self.assertRaises(PermissionError):
                    view.row(1)
            self.assertEqual(view.sent, 768)
            self.assertFalse(view.held)


if __name__ == "__main__":
    unittest.main()
