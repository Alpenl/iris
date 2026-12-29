"""Private native Linux display and accessibility bus for probe_linux_atspi.

The Linux runner provides Xvfb, Weston, dbus-daemon, at-spi2-core, libXtst
and GLib. No Python add-ons, login display, user's session bus or clipboard.
"""
from contextlib import contextmanager, nullcontext
import ctypes as c
import os
from pathlib import Path
import re
import select
import subprocess

if __package__:
    from .probe_native_window import environment, weston
else:
    from probe_native_window import environment, weston


PTR, STR, INT, SIZE, XID = c.c_void_p, c.c_char_p, c.c_int, c.c_size_t, c.c_ulong
PROPERTIES = "org.freedesktop.DBus.Properties"


def api(lib, name, result, *args):
    function = getattr(lib, name)
    function.restype, function.argtypes = result, args
    return function


def library(name):
    try:
        return c.CDLL(name)
    except OSError:
        raise RuntimeError("Linux AT-SPI needs " + name) from None


class BusError(RuntimeError):
    """Expose the error class only. D-Bus messages can contain filenames."""


class Bus:
    """Synchronous GDBus calls. Decode the typed response, never CLI pretty-print."""
    def __init__(self, address):
        if not address.startswith(("unix:path=", "unix:abstract=")) or ";" in address:
            raise RuntimeError("expected one local D-Bus address")
        self.gio = library("libgio-2.0.so.0")
        connect = api(self.gio, "g_dbus_connection_new_for_address_sync", PTR,
                      STR, INT, PTR, PTR, c.POINTER(PTR))
        self.invoke = api(self.gio, "g_dbus_connection_call_sync", PTR,
                          PTR, STR, STR, STR, STR, PTR, PTR, INT, INT, PTR, c.POINTER(PTR))
        self.parse = api(self.gio, "g_variant_parse", PTR, PTR, STR, PTR, PTR, PTR)
        self.kind = api(self.gio, "g_variant_get_type_string", STR, PTR)
        self.length = api(self.gio, "g_variant_n_children", SIZE, PTR)
        self.child = api(self.gio, "g_variant_get_child_value", PTR, PTR, SIZE)
        self.release = api(self.gio, "g_variant_unref", None, PTR)
        self.string = api(self.gio, "g_variant_get_string", STR, PTR, PTR)
        self.read = {key: api(self.gio, "g_variant_get_" + name, result, PTR)
                     for key, name, result in [(b"i", "int32", INT), (b"u", "uint32", c.c_uint),
                                               (b"b", "boolean", INT), (b"d", "double", c.c_double)]}
        error = PTR()
        # AUTHENTICATION_CLIENT | MESSAGE_BUS_CONNECTION, with a unique name.
        self.connection = connect(address.encode(), 1 | 8, None, None, c.byref(error))
        if not self.connection:
            self.failure(error)

    def failure(self, error):
        code = "D-Bus connection or request failed"
        if error:
            remote = api(self.gio, "g_dbus_error_get_remote_error", PTR, PTR)(error)
            if remote:
                code = c.string_at(remote).decode("ascii", errors="replace")
                api(self.gio, "g_free", None, PTR)(remote)
            api(self.gio, "g_error_free", None, PTR)(error)
        raise BusError(code)

    def close(self):
        api(self.gio, "g_object_unref", None, PTR)(self.connection)

    def unpack(self, value):
        kind = self.kind(value)
        if kind in (b"s", b"o"):
            return self.string(value, None).decode()
        if kind in self.read:
            result = self.read[kind](value)
            return bool(result) if kind == b"b" else result
        if kind[:1] not in (b"a", b"(", b"v") or self.length(value) > 4096:
            raise RuntimeError("unexpected D-Bus value")
        items = []
        for i in range(self.length(value)):
            child = self.child(value, i)
            try:
                items.append(self.unpack(child))
            finally:
                self.release(child)
        return items[0] if kind == b"v" else tuple(items)

    def call(self, owner, path, interface, method, reply, args="()"):
        # args is fixed by the driver, never sourced from the app's labels.
        parameters = self.parse(None, args.encode(), None, None, None)
        if not parameters:
            raise RuntimeError("invalid D-Bus method parameters")
        error = PTR()
        try:
            value = self.invoke(self.connection, owner.encode(), path.encode(), interface.encode(),
                                method.encode(), parameters, None, 0, 3000, None, c.byref(error))
        finally:
            self.release(parameters)
        if not value:
            self.failure(error)
        try:
            if self.kind(value) != ("(" + reply + ")").encode():
                raise RuntimeError("wrong D-Bus response type for " + method)
            result = self.unpack(value)
            return result[0] if len(result) == 1 else result
        finally:
            self.release(value)

    def get(self, owner, path, interface, name):
        return self.call(owner, path, PROPERTIES, "Get", "v", f"('{interface}', '{name}')")

    def set(self, owner, path, interface, name, literal):
        self.call(owner, path, PROPERTIES, "Set", "", f"('{interface}', '{name}', <{literal}>)")


def plate(pixels, color):
    """Require a contiguous central sample predominantly on the expected plate."""
    if len(pixels) < 9:
        return False

    def matches(pixel, shift):
        return ((pixel >> shift) & 255) >= 175 and ((pixel >> 8) & 255) <= 80 and (
            (pixel >> (16 - shift)) & 255) <= 80

    channel = {"red": 16, "blue": 0}[color]
    return (sum(matches(px, channel) for px in pixels) >= len(pixels) * 0.8
            and not any(matches(px, 16 - channel) for px in pixels))


class PrivateDisplay:
    """XTest is only bound to a newly started, cookie-protected Xvfb.

    On Wayland the X target is the outer Weston window. Iris gets only the
    Wayland socket. No input is sent through the user's X server.
    """
    def __init__(self, display, server):
        self.server = server
        self.window = None
        x = library("libX11.so.6")
        xtest = library("libXtst.so.6")
        self.query = api(x, "XQueryPointer", INT, PTR, XID, c.POINTER(XID), c.POINTER(XID),
                         *(c.POINTER(INT),) * 4, c.POINTER(c.c_uint))
        self.focus = api(x, "XGetInputFocus", INT, PTR, c.POINTER(XID), c.POINTER(INT))
        self.activate = api(x, "XSetInputFocus", INT, PTR, XID, INT, XID)
        self.sync = api(x, "XSync", INT, PTR, INT)
        self.keysym = api(x, "XStringToKeysym", XID, STR)
        self.keycode = api(x, "XKeysymToKeycode", c.c_ubyte, PTR, XID)
        self.edge = api(xtest, "XTestFakeKeyEvent", INT, PTR, c.c_uint, INT, XID)
        self.image = api(x, "XGetImage", PTR, PTR, XID, INT, INT, c.c_uint, c.c_uint, XID, INT)
        self.pixel = api(x, "XGetPixel", XID, PTR, INT, INT)
        self.destroy = api(x, "XDestroyImage", INT, PTR)
        self.close = api(x, "XCloseDisplay", INT, PTR)
        self.display = api(x, "XOpenDisplay", PTR, STR)(display.encode())
        if not self.display:
            raise RuntimeError("could not connect to private Xvfb")
        self.root = api(x, "XDefaultRootWindow", XID, PTR)(self.display)

    def active(self):
        if self.server.poll() is not None:
            raise RuntimeError("private Xvfb stopped")
        if self.window is None:
            # No window manager. Give the sole surface under Xvfb's initial
            # pointer keyboard focus once, without choosing a GPUI control.
            child = XID()
            if not self.query(self.display, self.root, c.byref(XID()), c.byref(child),
                              *(c.byref(INT()) for _ in range(4)), c.byref(c.c_uint())) or not child.value:
                return False
            self.window = child.value
            self.activate(self.display, self.window, 1, 0)
        focus = XID()
        self.focus(self.display, c.byref(focus), c.byref(INT()))
        if focus.value != self.window:
            raise RuntimeError("private keyboard target changed")
        return True

    def press(self, *keys):
        if not self.active():
            raise RuntimeError("no keyboard target")
        codes = [self.keycode(self.display, self.keysym(key.encode())) for key in keys]
        if not codes or not all(codes):
            raise RuntimeError("missing private key mapping")
        for down, order in [(1, codes), (0, reversed(codes))]:
            for code in order:
                if not self.edge(self.display, code, down, 0):
                    raise RuntimeError("XTest delivery failed")
        self.sync(self.display, 0)

    def visible(self, color):
        if not self.active():
            return False
        # A small sample of the private framebuffer, never saved or logged.
        image = self.image(self.display, self.root, 619, 386, 128, 128, -1, 2)
        if not image:
            raise RuntimeError("private framebuffer unavailable")
        try:
            return plate([self.pixel(image, x, y) for x in range(16, 128, 32)
                          for y in range(16, 128, 32)], color)
        finally:
            self.destroy(image)


@contextmanager
def child(command, root, env, *, announce=False, stderr=subprocess.DEVNULL):
    proc = subprocess.Popen(command, cwd=root, env=env, stdin=subprocess.DEVNULL,
                            stdout=subprocess.PIPE if announce else subprocess.DEVNULL,
                            stderr=stderr)
    try:
        yield proc
    finally:
        try:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=4)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=4)
                    raise RuntimeError("probe process failed to stop") from None
        finally:
            if proc.stdout:
                proc.stdout.close()


def announcement(proc):
    if select.select([proc.stdout], [], [], 10)[0]:
        line = os.read(proc.stdout.fileno(), 512)
        if line.endswith(b"\n") and proc.poll() is None:
            return line[:-1].decode("ascii")
    raise RuntimeError("private display or session bus failed to start")


@contextmanager
def desktop(root: Path, session):
    # Xauthority FamilyWild, empty address and number. -displayfd allocates
    # the actual number atomically. The cookie is only in this temporary root.
    auth = root / ".Xauthority"
    auth.write_bytes(b"\xff\xff\x00\x00\x00\x00\x00\x12MIT-MAGIC-COOKIE-1\x00\x10" + os.urandom(16))
    env = dict(PATH=os.environ["PATH"], LANG="C.UTF-8", XAUTHORITY=str(auth),
               XDG_RUNTIME_DIR=str(root), HOME=str(root), TMPDIR=str(root))
    xvfb = ["Xvfb", "-displayfd", "1", "-auth", auth, "-nolisten", "tcp",
            "-noreset", "-screen", "0", "1366x900x24"]
    daemon = ["dbus-daemon", "--session", "--nofork", "--nopidfile", "--print-address=1",
              "--address=unix:path=" + str(root / "bus")]
    with child(xvfb, root, env, announce=True) as server:
        number = announcement(server)
        if not re.fullmatch("[0-9]{1,5}", number):
            raise RuntimeError("invalid private display")
        env["DISPLAY"] = ":" + number
        env = environment("linux-x11", root, env)
        env["GSETTINGS_BACKEND"] = "memory"
        with child(daemon, root, env, announce=True) as daemon_process:
            env["DBUS_SESSION_BUS_ADDRESS"] = announcement(daemon_process)
            # The shared weston launcher and Xlib read these from this
            # dedicated probe process, never the login environment.
            keys = ("DISPLAY", "XAUTHORITY", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS")
            saved = {key: os.environ.get(key) for key in keys}
            os.environ.update({key: env[key] for key in keys})
            try:
                x = PrivateDisplay(env["DISPLAY"], server)
                try:
                    context = weston(root) if session == "linux-wayland" else nullcontext(env)
                    with context as inherited:
                        yield x, environment(session, root, inherited)
                        if daemon_process.poll() is not None or server.poll() is not None:
                            raise RuntimeError("private desktop exited during the probe")
                finally:
                    if server.poll() is None:
                        x.close(x.display)
            finally:
                for key, value in saved.items():
                    if value is None:
                        os.environ.pop(key, None)
                    else:
                        os.environ[key] = value
