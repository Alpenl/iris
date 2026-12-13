"""Read the synthetic transfer independently, without any clipboard write operation."""
import contextlib
import ctypes as c
import hashlib
import os
from pathlib import Path
import struct
import subprocess
import sys
import zlib

SIGNATURE = b"\x89PNG\r\n\x1a\n"
# Clockwise rotation of red/green/blue above half-yellow/transparent/cyan.
EXPECTED = bytes((255, 255, 0, 128, 255, 0, 0, 255, 0, 0, 0, 0,
                  0, 255, 0, 255, 0, 255, 255, 255, 0, 0, 255, 255))


def require(ok, reason):
    if not ok:
        raise AssertionError(reason)


def verify_png(data):
    """Only accept an untagged 2x3, 8-bit straight RGBA PNG. Decode every channel."""
    require(data.startswith(SIGNATURE) and len(data) < 131072, "missing or oversized PNG")
    pos, tags, compressed = len(SIGNATURE), [], bytearray()
    while pos < len(data):
        require(pos + 12 <= len(data), "truncated PNG")
        length, kind = struct.unpack_from(">I4s", data, pos)
        end = pos + 8 + length
        require(end + 4 <= len(data), "invalid PNG chunk size")
        payload = data[pos + 8:end]
        crc, = struct.unpack_from(">I", data, end)
        require(zlib.crc32(kind + payload) == crc, "invalid PNG checksum")
        if kind == b"IHDR":
            require(payload == struct.pack(">IIBBBBB", 2, 3, 8, 6, 0, 0, 0), "wrong PNG layout")
        elif kind == b"IDAT":
            compressed.extend(payload)
        elif kind == b"IEND":
            require(not payload, "invalid PNG end")
        else:
            raise AssertionError("unexpected PNG metadata")
        tags.append(kind)
        pos = end + 4
    require(tags and tags[0] == b"IHDR" and tags[-1] == b"IEND" and set(tags[1:-1]) == {b"IDAT"},
            "unexpected PNG chunk order")
    codec = zlib.decompressobj()
    raw = codec.decompress(bytes(compressed), 28)
    require(codec.eof and not codec.unused_data and len(raw) == 27, "invalid PNG raster size")
    pixels = bytearray(24)
    for row in range(3):
        filter_type = raw[row * 9]
        require(filter_type <= 4, "invalid PNG filter")
        for col in range(8):
            i = 8 * row + col
            left = pixels[i - 4] if col >= 4 else 0
            up = pixels[i - 8] if row else 0
            corner = pixels[i - 12] if row and col >= 4 else 0
            ideal = left + up - corner
            paeth = min((left, up, corner), key=lambda n: abs(n - ideal))
            predictor = (0, left, up, (left + up) // 2, paeth)[filter_type]
            pixels[i] = (raw[row * 9 + 1 + col] + predictor) & 255
    require(pixels == EXPECTED, "wrong PNG orientation, pixel colour or transparency")
    return hashlib.sha256(pixels).hexdigest()


def verify_dib(data):
    require(148 <= len(data) <= 256, "invalid DIB allocation")
    require(struct.unpack_from("<IiiHHII", data) == (124, 2, -3, 1, 32, 3, 24), "invalid top-down DIBV5")
    require(struct.unpack_from("<5I", data, 40) == (0xff0000, 0xff00, 0xff, 0xff000000, 0x73524742),
            "invalid DIB masks or colour space")
    require(not any(data[32:40] + data[60:108] + data[112:124] + data[148:]), "unexpected DIB metadata")
    pixels = bytearray(data[124:148])
    pixels[::4], pixels[2::4] = pixels[2::4], pixels[::4]
    require(pixels == EXPECTED, "wrong DIB orientation, pixel colour or transparency")


def authorized_desktop(allow, platform, env):
    if not allow:
        return False
    if platform == "darwin":
        return True
    return (platform == "win32" and env.get("GITHUB_ACTIONS") == "true"
            and env.get("RUNNER_ENVIRONMENT") == "github-hosted" and env.get("RUNNER_OS") == "Windows")


class MacReceiver:
    name = "NSImage+NSURL"

    def __init__(self, root, nonce, path):
        self.root = root
        self.nonce = nonce
        self.path = path
        self.probe = root / "receiver"
        source = Path(__file__).with_name("tests") / "photo_transfer_receiver.m"
        subprocess.run(["/usr/bin/clang", "-Os", "-fno-modules", "-fobjc-arc", "-Wall", "-Wextra",
                        "-Werror", source, "-framework", "AppKit", "-framework", "CoreGraphics",
                        "-o", self.probe], cwd=root, env=dict(os.environ, TMPDIR=str(root)), check=True)

    def invoke(self, op):
        result = subprocess.run([self.probe, op, self.nonce, self.path], cwd=self.root, timeout=15,
                                capture_output=True)
        require(result.returncode == 0, f"independent AppKit {op} receiver failed")
        return result.stdout

    def revision(self):
        return int(self.invoke("revision"))

    def receive(self, kind, before, pid):
        require(self.revision() != before, "no new data on the named pasteboard")
        data = self.invoke(kind)
        return verify_png(data) if kind == "image" else int(data)

    def close(self):
        self.invoke("release")


class WindowsReceiver:
    name = "CF_DIBV5+CF_HDROP"

    def __init__(self, path, allow):
        require(sys.platform == "win32" and authorized_desktop(allow, sys.platform, os.environ),
                "an isolated GitHub-hosted Windows runner is required")
        self.path = path
        user, kernel, shell = [c.WinDLL(name, use_last_error=True) for name in ("user32", "kernel32", "shell32")]

        def api(lib, name, result, *args):
            fn = getattr(lib, name)
            fn.argtypes, fn.restype = args, result
            return fn

        handle, uint = c.c_void_p, c.c_uint32
        self.revision = api(user, "GetClipboardSequenceNumber", uint)
        self.open = api(user, "OpenClipboard", c.c_int, handle)
        self.close_clip = api(user, "CloseClipboard", c.c_int)
        self.owner = api(user, "GetClipboardOwner", handle)
        self.owner_pid = api(user, "GetWindowThreadProcessId", uint, handle, c.POINTER(uint))
        self.get = api(user, "GetClipboardData", handle, uint)
        self.format = api(user, "RegisterClipboardFormatW", uint, c.c_wchar_p)
        self.size = api(kernel, "GlobalSize", c.c_size_t, handle)
        self.lock = api(kernel, "GlobalLock", handle, handle)
        self.unlock = api(kernel, "GlobalUnlock", c.c_int, handle)
        self.query = api(shell, "DragQueryFileW", uint, handle, uint, c.c_wchar_p, uint)

    def read_block(self, fmt):
        block = self.get(fmt)
        require(block, "missing Win32 format")
        size = self.size(block)
        require(0 < size <= 131072, "unexpected clipboard block size")
        pointer = self.lock(block)
        require(pointer, "clipboard lock failed")
        try:
            return c.string_at(pointer, size)
        finally:
            self.unlock(block)

    def receive(self, kind, before, pid):
        require(self.open(None), "cannot open isolated clipboard")
        try:
            owner = c.c_uint32()
            require(self.owner_pid(self.owner(), c.byref(owner)) and owner.value == pid,
                    "another process owns the clipboard")
            require(self.revision() != before, "no new clipboard data")
            if kind == "image":
                verify_dib(self.read_block(17))
                png = self.read_block(self.format("PNG"))
                # GlobalSize may include unused zeroed allocation padding.
                end = png.find(b"\0\0\0\0IEND\xaeB\x60\x82")
                require(end >= 0 and not any(png[end + 12:]), "invalid PNG allocation padding")
                return verify_png(png[:end + 12])
            drop = self.get(15)
            require(drop, "missing CF_HDROP")
            count = self.query(drop, 0xffffffff, None, 0)
            require(count == 1, "expected exactly one file reference")
            length = self.query(drop, 0, None, 0)
            require(0 < length <= 32767, "invalid CF_HDROP path length")
            path = c.create_unicode_buffer(length + 1)
            require(self.query(drop, 0, path, length + 1) == length, "truncated CF_HDROP path")
            require(Path(path.value) == self.path, "unexpected CF_HDROP path")
            return count
        finally:
            self.close_clip()


@contextlib.contextmanager
def receiver(root, nonce, path, allow):
    require(authorized_desktop(allow, sys.platform, os.environ), "desktop test was not authorized")
    if sys.platform == "win32":
        yield WindowsReceiver(path, allow)
    else:
        probe = MacReceiver(root, nonce, path)
        try:
            yield probe
        finally:
            probe.close()
