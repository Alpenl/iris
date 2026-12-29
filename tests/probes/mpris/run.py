"""Drive Iris MPRIS on a disposable Linux desktop. Use an ordinary Iris build.

The session bus controls playback. A separate AT-SPI connection checks the
actual Iris process, windows, button label and clock. No human input, desktop
media shortcuts, audio device, login bus or user media are involved.
"""

import argparse
from contextlib import closing
import math
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
try:
    import probe_linux_atspi as ax
    from probe_linux_session import Bus, BusError, PROPERTIES, child, desktop
    from probe_native_window import linux_player_environment
finally:
    del sys.path[0]


APP = "org.mpris.MediaPlayer2"
NAME = APP + ".IrisNext"
PLAYER = APP + ".Player"
PATH = "/org/mpris/MediaPlayer2"
DAEMON = (ax.DBUS, "/org/freedesktop/DBus", ax.DBUS)
NO_OWNER = ax.DBUS + ".Error.NameHasNoOwner"
SESSIONS = ("linux-x11", "linux-wayland")


class MediaBus(Bus):
    """Extend the shared GLib transport for a{sv}, retaining variant types."""
    def unpack(self, value):
        kind = self.kind(value)
        if kind not in (b"{sv}", b"v"):
            return super().unpack(value)
        result = []
        for index in range(self.length(value)):
            part = self.child(value, index)
            try:
                if kind == b"v":
                    return self.kind(part), self.unpack(part)
                result.append(self.unpack(part))
            finally:
                self.release(part)
        return tuple(result)

    def properties(self, owner, interface):
        return self.call(owner, PATH, PROPERTIES, "GetAll", "a{sv}", f"('{interface}',)")


def fields(items):
    result = dict(items)
    if len(result) != len(items):
        raise RuntimeError("duplicate D-Bus property")
    return result


def status(items):
    values = fields(items)
    if values.get("CanControl") == (b"b", False):
        return None
    metadata = values.pop("Metadata", None)
    if not metadata or metadata[0] != b"a{sv}":
        raise RuntimeError("missing typed MPRIS metadata")
    if fields(metadata[1]) != {
        "mpris:trackid": (b"o", PATH + "/Track/Current"), "xesam:title": (b"s", "Iris Next"),
    }:
        raise RuntimeError("unexpected MPRIS metadata")
    playback = values.pop("PlaybackStatus", None)
    if playback not in ((b"s", "Playing"), (b"s", "Paused")):
        raise RuntimeError("unexpected MPRIS playback status")
    if values == capabilities(False):
        return None  # A toggle has been submitted but is not confirmed.
    if values != capabilities(True):
        raise RuntimeError("unexpected MPRIS capabilities or exposed properties")
    return playback[1]


def capabilities(available):
    return {key: (b"b", flag) for key, flag in (
        ("CanPlay", available), ("CanPause", available), ("CanControl", True),
        ("CanSeek", False), ("CanGoNext", False), ("CanGoPrevious", False),
    )}


def endpoint(bus, pid):
    try:
        owner = bus.call(*DAEMON, "GetNameOwner", "s", f"('{NAME}',)")
    except BusError as error:
        if str(error) == NO_OWNER:
            return None
        raise
    if (not re.fullmatch(r":\d+\.\d+", owner)
            or bus.call(*DAEMON, "GetConnectionUnixProcessID", "u", f"('{owner}',)") != pid):
        raise RuntimeError("MPRIS name does not belong to this Iris process")
    return owner


def gone(bus, owner):
    return not bus.call(*DAEMON, "NameHasOwner", "b", f"('{owner}',)")


def reject_stale(bus, owner):
    # Never send to NAME here. A replacement may already own it.
    try:
        bus.call(owner, PATH, PLAYER, "Pause", "")
    except BusError as error:
        if str(error) in (NO_OWNER, ax.DBUS + ".Error.ServiceUnknown"):
            return
        raise
    raise RuntimeError("retired MPRIS connection still answered")


def progress(elapsed, first, current, expected):
    if not all(isinstance(x, float) and math.isfinite(x) and 0 <= x < 50 for x in (first, current)):
        raise RuntimeError("invalid native playback clock")
    advance = current - first
    if expected == "Paused":
        if abs(advance) > .05:
            raise RuntimeError("native clock moved while paused")
        return elapsed >= 1.1
    if not -.05 <= advance <= elapsed + 1:
        raise RuntimeError("unexpected seek during playback")
    return elapsed >= .5 and advance >= .3


def windows(rows, app, original, clock):
    # The shared single-window guard deliberately rejects two frames.
    frames = {}
    clocks = []
    for ref, application, parent, _, _, _, name, role, _, state in rows:
        if role == ax.SLIDER and name == "播放进度":
            clocks.append(ref)
        if role != ax.FRAME:
            continue
        if (ref[0] != app or parent != (app, ax.ROOT) or application != parent
                or ref[1] in frames or len(state) != 2 or state[0] & ax.DEFUNCT):
            raise RuntimeError("foreign, duplicate or defunct Iris frame")
        frames[ref[1]] = bool(state[0] & ax.ACTIVE)
    if original not in frames or len(frames) > 2:
        raise RuntimeError("lost original window or unexpected extra window")
    if clocks != [(app, clock)]:
        raise RuntimeError("original playback clock replaced, missing or duplicated")
    return frames


def clips(root):
    paths = ax.inputs(root)
    for path in paths:
        # Keep the shared reversible test pattern. Give 50 seconds per clip
        # for window creation and observations on software rendering.
        header, data = path.read_bytes().split(b"\n", 1)
        path.write_bytes(header.replace(b" F10:1 ", b" F2:1 ") + b"\n" + data)
    return paths


class Trial:
    def __init__(self, ui, bus, session):
        self.ui, self.bus, self.session = ui, bus, session
        self.owner = self.peer = None
        self.used = set()

    def frames(self):
        ui = self.ui
        if ui.player.poll() is not None or ui.pid(ui.owner) != ui.player.pid:
            raise RuntimeError("AT-SPI process changed")
        return windows(ui.bus.call(ui.owner, ax.CACHE, ax.ATSPI + "Cache", "GetItems", ax.ITEMS),
                       ui.owner, ui.window, self.clock.path)

    def verify_target(self):
        expected = {self.ui.window: self.peer is None}
        if self.peer:
            expected[self.peer] = True
        if self.frames() != expected:
            raise RuntimeError("unexpected keyboard focus or target window")
        if endpoint(self.bus, self.ui.player.pid) != self.owner:
            raise RuntimeError("MPRIS target changed or published in a restricted mode")

    def ready(self, expected):
        self.verify_target()
        if self.owner and status(self.bus.properties(self.owner, PLAYER)) != expected:
            return False
        label = "暂停" if expected == "Playing" else "播放"
        return self.ui.property(self.button, "Accessible", "Name") == label

    def observe(self, expected):
        ui = self.ui
        ui.wait(expected + " transport and MPRIS publication", lambda: self.ready(expected))

        def read():
            return ui.property(self.clock, "Value", "CurrentValue")

        first = read()
        start = time.monotonic()

        def confirmed():
            if not self.ready(expected):
                raise RuntimeError("MPRIS and native transport no longer agree")
            return progress(time.monotonic() - start, first, read(), expected)

        ui.wait(expected + " native playback clock", confirmed)

    def command(self, method, before, after):
        if not self.owner or not self.ready(before):
            raise RuntimeError("MPRIS command target not ready")
        self.bus.call(self.owner, PATH, PLAYER, method, "")
        self.observe(after)

    def bind(self, index=None):
        ui = self.ui
        if index:
            name = (ax.FIRST, ax.SECOND)[index - 1]
            ui.control("input-status", f"{index}/2  已选媒体  {name}", ax.STATUS)
        self.button = ui.control("transport", "暂停")
        self.clock = ui.control("position", "播放进度", ax.SLIDER)
        if ui.property(self.clock, "Value", "MaximumValue") != 50.:
            raise RuntimeError("unexpected duration for selected clip")
        if index:
            previous = self.owner

            def fresh():
                try:
                    owner = endpoint(self.bus, ui.player.pid)
                except BusError as error:
                    # The previous unique name can disappear between
                    # GetNameOwner and GetConnectionUnixProcessID.
                    if previous and str(error) == NO_OWNER:
                        return None
                    raise
                if not owner or owner == previous:
                    return None
                if owner in self.used:
                    raise RuntimeError("a retired MPRIS connection was reused")
                return owner

            self.owner = ui.wait("new MPRIS owner for selected load", fresh)
            self.used.add(self.owner)
            if previous:
                ui.wait("previous MPRIS connection release", lambda: gone(self.bus, previous))
                self.verify_target()
                reject_stale(self.bus, previous)
            color = ("red", "blue")[index - 1]
            ui.wait("selected " + color + " frame", lambda: ui.display.visible(color))
        self.observe("Playing")

    def restricted(self):
        self.bind()
        self.ui.pause()
        self.observe("Paused")
        self.ui.click(self.ui.control("transport", "播放"))
        self.observe("Playing")

    def finish_queue(self):
        # The last item has no automatic successor. Prove the name goes
        # away with Iris still alive, before Page Up selects a new owner.
        self.verify_target()
        self.ui.set_value(self.clock, 48.5)
        self.ui.control("transport", "重新播放")
        if self.ui.property(self.clock, "Value", "CurrentValue") != 50.:
            raise RuntimeError("queue did not reach its natural end")
        self.ui.wait("MPRIS withdrawal at end of queue",
                     lambda: gone(self.bus, NAME) and gone(self.bus, self.owner))
        self.ui.guard()
        self.ui.control("transport", "重新播放")

    def peer_focus(self):
        ui = self.ui
        first_surface = ui.display.window
        ui.key(ax.CTRL, "n")

        def peer():
            others = set(self.frames()) - {ui.window}
            return next(iter(others), None)

        self.peer = ui.wait("second Iris window", peer)
        if self.session == "linux-x11":
            # Bare Xvfb has no window manager. Transfer keyboard focus once
            # to the newly mapped surface, then require the AT-SPI transition.
            ui.display.window = None
            if not ui.display.active() or ui.display.window == first_surface:
                raise RuntimeError("X11 did not map a second keyboard target")
        ui.wait("empty peer owns keyboard focus",
                lambda: self.frames() == {ui.window: False, self.peer: True})
        self.command("PlayPause", "Playing", "Paused")
        self.command("PlayPause", "Paused", "Playing")
        self.verify_target()
        ui.display.press(ax.CTRL, "w")
        ui.wait("empty peer closed", lambda: len(self.frames()) == 1)
        self.peer = None
        if self.session == "linux-x11":
            ui.display.window = None
            if not ui.display.active() or ui.display.window != first_surface:
                raise RuntimeError("original X11 surface was not restored")
        ui.wait("original window active", lambda: self.frames() == {ui.window: True})
        self.observe("Playing")

    def ordinary(self):
        self.bind(1)
        if fields(self.bus.properties(self.owner, APP)) != {
            "Identity": (b"s", "Iris Next"), "CanQuit": (b"b", False),
            "CanRaise": (b"b", False), "HasTrackList": (b"b", False),
            "SupportedUriSchemes": (b"as", ()), "SupportedMimeTypes": (b"as", ()),
        }:
            raise RuntimeError("unexpected MPRIS application properties")
        self.verify_target()
        try:
            self.bus.call(self.owner, PATH, PLAYER, "Next", "")
        except BusError as error:
            if str(error) != ax.DBUS + ".Error.NotSupported":
                raise
        else:
            raise RuntimeError("MPRIS unexpectedly accepted Next")
        self.command("Pause", "Playing", "Paused")
        self.command("Play", "Paused", "Playing")
        print(self.session, "MPRIS checking playback with focus on an empty peer", flush=True)
        self.peer_focus()
        for key, index in (("Page_Down", 2), ("Page_Up", 1)):
            print(self.session, "MPRIS checking load replacement", index, flush=True)
            self.ui.key(key)
            self.bind(index)
            self.command("Pause", "Playing", "Paused")
            self.command("Play", "Paused", "Playing")
            if index == 2:
                self.finish_queue()

    def shutdown(self):
        self.verify_target()
        self.ui.shutdown()
        if not gone(self.bus, NAME):
            raise RuntimeError("MPRIS name survived shutdown")
        if self.owner:
            if not gone(self.bus, self.owner):
                raise RuntimeError("MPRIS owner survived shutdown")
            reject_stale(self.bus, self.owner)


def run(binary, session):
    if sys.platform != "linux" or session not in SESSIONS:
        raise RuntimeError("MPRIS requires a Linux virtual desktop")
    for tool in ["Xvfb", "dbus-daemon"] + (["weston"] if session == "linux-wayland" else []):
        if not shutil.which(tool):
            raise RuntimeError("missing required program " + tool)
    binary = binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="iris-mpris-", dir="/tmp") as tmp:
        root = Path(tmp).resolve()
        files = clips(root)
        with desktop(root, session) as (display, env):
            address = env["DBUS_SESSION_BUS_ADDRESS"]
            accessibility = ax.accessibility_address(address)
            env = linux_player_environment(binary, env, os.environ.get("MPV_LIB_DIR"))
            with closing(MediaBus(address)) as bus, closing(Bus(accessibility)) as tree:
                for mode in ("", "--private-window", "--safe-mode"):
                    print(session, "MPRIS checking", mode or "ordinary playback", flush=True)
                    if not gone(bus, NAME):
                        raise RuntimeError("unexpected existing MPRIS owner")
                    args = [mode, files[0]] if mode else files
                    display.window = None
                    with child([binary, *args], root, env) as player:
                        trial = Trial(ax.Probe(player, display, tree), bus, session)
                        profiles = list(root.glob("iris-next-dev-*"))
                        if len(profiles) != 1 or not (profiles[0] / "session.lock").is_file():
                            raise RuntimeError("missing or ambiguous temporary profile")
                        if mode:
                            trial.restricted()
                        else:
                            trial.ordinary()
                        trial.shutdown()
                    if any(root.glob("iris-next-dev-*")):
                        raise RuntimeError("temporary Iris profile not released")
    print("Verified MPRIS on", session, "virtual display. Physical media keys remain untested.")


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--bin", type=Path, required=True, help="ordinary Linux Iris executable")
    parser.add_argument("--session", choices=SESSIONS, required=True)
    args = parser.parse_args()
    try:
        run(args.bin, args.session)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"MPRIS probe launch or cleanup failed ({type(error).__name__})")


if __name__ == "__main__":
    main()
