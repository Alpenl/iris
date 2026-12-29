"""Exercise native AT-SPI on an ordinary Linux Iris build in a disposable desktop.

python3 -B scripts/probe_linux_atspi.py --bin target/debug/iris --session linux-x11
python3 -B scripts/probe_linux_atspi.py --bin target/debug/iris --session linux-wayland

The latter runs Weston on a private Xvfb. These are real system tree and virtual
display observations, not physical keyboard, IME, hardware or Orca results.
"""
import argparse
from contextlib import closing
from dataclasses import dataclass
import math
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

if __package__:
    from .probe_linux_session import Bus, BusError, child, desktop
    from .probe_native_window import linux_player_environment, write_clip
else:
    from probe_linux_session import Bus, BusError, child, desktop
    from probe_native_window import linux_player_environment, write_clip


ATSPI = "org.a11y.atspi."
DBUS = "org.freedesktop.DBus"
ROOT = "/org/a11y/atspi/accessible/root"
CACHE = "/org/a11y/atspi/cache"
ITEMS = "a((so)(so)(so)iiassusau)"
UNKNOWN_OBJECT = DBUS + ".Error.UnknownObject"
DIALOG, FRAME, BUTTON, SLIDER, STATUS, APPLICATION, ENTRY, DOCUMENT = 16, 23, 43, 51, 54, 75, 79, 82
ACTIVE, DEFUNCT, EDITABLE, ENABLED = 1 << 1, 1 << 6, 1 << 7, 1 << 8
FOCUSABLE, FOCUSED, MODAL = 1 << 11, 1 << 12, 1 << 16
SENSITIVE, SHOWING, VISIBLE = 1 << 24, 1 << 25, 1 << 30
FIRST, SECOND = "Iris 红 蓝 #1.y4m", "Iris 蓝 红 #2.y4m"
SEARCH = ("palette-search", "搜索命令和设置", ENTRY)
LAUNCHER = ("open-palette", "命令面板")
OPEN = ("open", "打开文件")
BACK = ("palette-back", "关闭")
SETTINGS = ("palette-open_settings", "打开设置…")
VIDEO_KEYS = ("palette-row-0", "视频快捷键")
BINDING = ("binding-toggle_pause", "播放 / 暂停")
RECORD = ("palette-row-0", "录制主快捷键")
EDITOR = "视频 · 播放 / 暂停"
CTRL, SHIFT = "Control_L", "Shift_L"


def inputs(root):
    first, second = root / FIRST, root / SECOND
    write_clip(first)
    header, frames = first.read_bytes().split(b"\n", 1)
    half = len(frames) // 2
    # Identical geometry and duration. A changed title alone cannot prove playback switched.
    with second.open("xb") as clip:
        clip.write(header + b"\n" + frames[half:] + frames[:half])
    return first, second


def find_owner(children, pid, expected):
    matches = []
    for name, path in children:
        if not re.fullmatch(r":\d+\.\d+", name) or path != ROOT:
            raise RuntimeError("invalid AT-SPI registry entry")
        if pid(name) == expected:
            matches.append(name)
    if len(matches) > 1:
        raise RuntimeError("ambiguous AT-SPI application")
    return matches[0] if matches else None


@dataclass(frozen=True)
class Node:
    path: str
    parent: str
    role: int
    name: str
    description: str
    interfaces: tuple
    state: int

    def usable(self):
        required = ENABLED | FOCUSABLE | SENSITIVE | SHOWING | VISIBLE
        if self.role == ENTRY:
            required |= EDITABLE
        interface = {BUTTON: "Action", ENTRY: "Text", SLIDER: "Value", DOCUMENT: "Component"}
        return (self.state & required == required and ATSPI + "Component" in self.interfaces
                and ATSPI + interface[self.role] in self.interfaces)


class Tree:
    """One atomic Cache.GetItems snapshot from the pinned player's unique name."""
    def __init__(self, owner, rows):
        self.nodes = {}
        self.focus = None
        for ref, app, parent, _, _, interfaces, name, role, description, states in rows:
            path = ref[1]
            if (app != (owner, ROOT) or ref[0] != owner or path in self.nodes
                    or not path.startswith("/org/a11y/atspi/accessible/")
                    or (path != ROOT and parent[0] != owner)
                    or ATSPI + "Accessible" not in interfaces or len(states) != 2):
                raise RuntimeError("foreign, duplicate or malformed AT-SPI node")
            flags = states[0] | (states[1] << 32)
            if flags & DEFUNCT:
                raise RuntimeError("defunct node still published")
            if flags & FOCUSED:
                if self.focus:
                    raise RuntimeError("multiple focused nodes")
                self.focus = path
            self.nodes[path] = Node(path, parent[1], role, name, description, interfaces, flags)
        frames = [n for n in self.nodes.values() if n.role == FRAME]
        dialogs = [n for n in self.nodes.values() if n.role == DIALOG]
        if (ROOT not in self.nodes or self.nodes[ROOT].role != APPLICATION
                or len(frames) != 1 or frames[0].parent != ROOT or len(dialogs) > 1):
            raise RuntimeError("missing or ambiguous application, frame or dialog")
        self.window = frames[0].path
        self.active = bool(frames[0].state & ACTIVE)
        self.dialog = dialogs[0].name if dialogs else None
        if dialogs and (not self.dialog or not dialogs[0].state & MODAL):
            raise RuntimeError("missing modal state or title")
        for node in self.nodes.values():
            if node.path in (self.window, ROOT):
                continue
            parent, seen = node.parent, {node.path}
            while parent != self.window:
                if parent not in self.nodes or parent in seen or parent == ROOT:
                    raise RuntimeError("disconnected or cyclic AT-SPI subtree")
                seen.add(parent)
                parent = self.nodes[parent].parent
            if dialogs and (node.role in (BUTTON, ENTRY, DOCUMENT, SLIDER, STATUS)
                            or node.state & (FOCUSABLE | FOCUSED) or ATSPI + "Action" in node.interfaces):
                if dialogs[0].path not in seen or node.role == SLIDER:
                    raise RuntimeError("background control leaked into modal tree")


def matches_range(values, expected, maximum):
    low, actual, high = values
    return (all(isinstance(n, float) and math.isfinite(n) for n in values) and low == 0 and high == maximum
            and low <= actual <= high and abs(expected - actual) < 0.05)


def require_retired(action):
    try:
        action()
    except BusError as error:
        if str(error) == UNKNOWN_OBJECT:
            return
        raise
    raise RuntimeError("retained AT-SPI object still accepted a request")


def accessibility_address(address):
    with closing(Bus(address)) as session:
        service, path, status = "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Status"
        session.set(service, path, status, "IsEnabled", "true")
        if session.get(service, path, status, "IsEnabled") is not True:
            raise RuntimeError("private AT-SPI bus is not enabled")
        return session.call(service, path, service, "GetAddress", "s")


class ShutdownFailure(RuntimeError):
    def __init__(self, code):
        self.code = code
        kind = f"signal {-code}" if code < 0 else f"exit {code}"
        super().__init__(f"player failed during shutdown ({kind})")


class Probe:
    def __init__(self, player, display, bus):
        self.player, self.display, self.bus = player, display, bus
        self.window = self.focus = None
        self.until = time.monotonic() + 100
        self.owner = self.wait("AT-SPI registration", lambda: find_owner(
            self.applications(), self.pid, self.player.pid))
        self.wait("virtual keyboard target", display.active)
        self.window = self.wait("active application frame", self.snapshot).window

    def wait(self, step, read, *, shutdown=False):
        """Only read operations may be polled. Never repeat an action or keystroke."""
        end = min(self.until, time.monotonic() + 9)
        while time.monotonic() < end:
            if not shutdown and self.player.poll() is not None:
                raise RuntimeError("player exited during " + step)
            try:
                result = read()
            except BusError as error:
                # Cache publication can precede interface registration on the same bus.
                if shutdown or str(error) not in (UNKNOWN_OBJECT, DBUS + ".Error.UnknownInterface"):
                    raise
            else:
                if result and time.monotonic() < end:
                    return result
            time.sleep(0.04)
        raise RuntimeError("timed out waiting for " + step)

    def applications(self):
        return self.bus.call(ATSPI + "Registry", ROOT, ATSPI + "Accessible", "GetChildren", "a(so)")

    def pid(self, owner):
        return self.bus.call(DBUS, "/org/freedesktop/DBus", DBUS, "GetConnectionUnixProcessID",
                             "u", f"('{owner}',)")

    def snapshot(self):
        rows = self.bus.call(self.owner, CACHE, ATSPI + "Cache", "GetItems", ITEMS)
        if not self.window and len(rows) < 2:
            return None
        tree = Tree(self.owner, rows)
        if self.window and self.window != tree.window:
            raise RuntimeError("AT-SPI window changed")
        if not tree.active:
            if not self.window:
                return None
            raise RuntimeError("AT-SPI window lost focus")
        return tree

    def guard(self, target=None):
        if self.player.poll() is not None or self.pid(self.owner) != self.player.pid:
            raise RuntimeError("player identity changed")
        tree = self.snapshot()
        if self.focus and self.focus != tree.focus:
            raise RuntimeError("lost expected keyboard focus")
        if target and tree.nodes.get(target.path) != target:
            raise RuntimeError("action target changed")
        return tree

    def control(self, identity, name, role=BUTTON, *, dialog=None, focus=False, hint=None):
        def read():
            tree = self.snapshot()
            if tree.dialog != dialog:
                return None
            found = []
            for node in tree.nodes.values():
                if node.role != role:
                    continue
                # Look up the public ID before comparing the changing label.
                # Seeing both a stale Pause and a fresh Play is a failure.
                if identity:
                    if self.property(node, "Accessible", "AccessibleId") == identity:
                        found.append(node)
                elif node.name == name:
                    found.append(node)
            if len(found) > 1:
                raise RuntimeError("ambiguous native control")
            if not found or found[0].name != name:
                return None
            node = found[0]
            if ((role == STATUS and node.state & (VISIBLE | SHOWING) != (VISIBLE | SHOWING))
                    or (role != STATUS and not node.usable()) or (focus and node.path != tree.focus)
                    or (hint is not None and node.description != hint)):
                return None
            # Establish that even a subsequently retired button had a live
            # Action interface before we retain it. Never poll DoAction.
            if role == BUTTON and self.call(node, "Action", "GetName", "s", "(0,)") != "click":
                raise RuntimeError("missing native click action")
            return node

        node = self.wait(f"{dialog or 'player'} {identity or 'status'} {name}", read)
        if focus:
            self.focus = node.path
        return node

    def focused(self, *control, **context):
        return self.control(*control, focus=True, **context)

    def property(self, node, interface, name):
        return self.bus.get(self.owner, node.path, ATSPI + interface, name)

    def call(self, node, interface, method, reply, args="()"):
        return self.bus.call(self.owner, node.path, ATSPI + interface, method, reply, args)

    def grab(self, *control):
        node = self.control(*control)
        self.guard(node)
        if not self.call(node, "Component", "GrabFocus", "b"):
            raise RuntimeError("AT-SPI GrabFocus rejected")
        if self.focused(*control).path != node.path:
            raise RuntimeError("focus moved to a replacement object")

    def click(self, node):
        self.guard(node)
        if node.role != BUTTON or not self.call(node, "Action", "DoAction", "b", "(0,)"):
            raise RuntimeError("AT-SPI click rejected")
        self.focus = None

    def key(self, *keys):
        self.guard()
        self.display.press(*keys)
        self.focus = None

    def set_value(self, node, value):
        self.bus.set(self.owner, node.path, ATSPI + "Value", "CurrentValue", str(float(value)))

    def retired(self, node):
        live = self.guard()
        if node.path in live.nodes:
            raise RuntimeError("old AT-SPI object reused")
        if node.role == SLIDER:
            require_retired(lambda: self.set_value(node, 7))
        elif node.role == ENTRY:
            require_retired(lambda: self.call(node, "Text", "SetCaretOffset", "b", "(0,)"))
        else:
            require_retired(lambda: self.call(node, "Action", "DoAction", "b", "(0,)"))
        self.guard()

    def text(self, field, value, *, caret=None, selected=False):
        expected = len(value) if caret is None else caret

        def match():
            return (self.snapshot().focus == field.path
                    and self.property(field, "Text", "CharacterCount") == len(value)
                    and self.property(field, "Text", "CaretOffset") == expected
                    and self.call(field, "Text", "GetText", "s", "(0, -1)") == value
                    and self.call(field, "Text", "GetNSelections", "i") == int(selected)
                    and (not selected or self.call(field, "Text", "GetSelection", "ii", "(0,)") == (0, len(value))))
        self.wait("AT-SPI text, caret and selection", match)
        self.focus = field.path

    def slider(self, identity, value, *, write=False):
        name, maximum = {"volume": ("音量", 100), "position": ("播放进度", 10)}[identity]
        node = self.control(identity, name, SLIDER)
        if write:
            self.guard(node)
            self.set_value(node, value)
        fields = ("MinimumValue", "CurrentValue", "MaximumValue")
        self.wait(identity + " range", lambda: matches_range(
            tuple(self.property(node, "Value", field) for field in fields), value, maximum))
        return node

    def shutdown(self):
        self.key(CTRL, "w")
        code = self.player.wait(timeout=8)
        if code:
            raise ShutdownFailure(code)
        self.wait("registry removal", lambda: not self.bus.call(
            DBUS, "/org/freedesktop/DBus", DBUS, "NameHasOwner", "b", f"('{self.owner}',)")
            and not any(name == self.owner for name, _ in self.applications()), shutdown=True)

    def pause(self):
        self.click(self.control("transport", "暂停"))
        return self.control("transport", "播放")

    def resume(self, *, shortcut=False):
        self.slider("position", 1.5)
        if shortcut:
            self.key("F10")
        else:
            self.click(self.control("transport", "播放"))
        self.control("transport", "暂停")
        clock = self.control("position", "播放进度", SLIDER)
        self.wait("advancing playback clock", lambda: 1.7 < self.property(clock, "Value", "CurrentValue") < 10.)
        if shortcut:
            self.key("F10")
            self.control("transport", "播放")
        else:
            self.pause()
        self.slider("position", 1.5, write=True)

    def seek(self):
        self.pause()
        self.key("Tab")
        self.focused(*OPEN)
        self.key(CTRL, "g")
        title = "跳转到指定时间"
        field = self.focused("seek-field", "跳转时间", ENTRY, dialog=title)
        cancel = self.control("jump-cancel", "取消", dialog=title)
        self.control("jump-accept", "跳转", dialog=title)
        self.key("8")
        self.text(field, "8")
        self.key(CTRL, "a")
        self.text(field, "8", selected=True)
        self.guard()
        if not self.call(field, "Text", "SetCaretOffset", "b", "(0,)"):
            raise RuntimeError("AT-SPI caret action rejected")
        self.text(field, "8", caret=0)
        self.key("Return")
        self.focused(*OPEN)
        self.slider("position", 8)
        self.wait("blue plate after time entry", lambda: self.display.visible("blue"))

        self.key(CTRL, "g")
        current = self.focused("seek-field", "跳转时间", ENTRY, dialog=title)
        self.retired(field)
        self.retired(cancel)
        self.text(current, "")
        self.key(SHIFT, "Tab")
        self.focused("jump-accept", "跳转", dialog=title)
        self.key(SHIFT, "Tab")
        self.click(self.focused("jump-cancel", "取消", dialog=title))
        self.focused(*OPEN)
        self.slider("position", 8)
        self.slider("volume", 37, write=True)
        self.slider("position", 1.5, write=True)
        self.wait("red plate after AT-SPI seek", lambda: self.display.visible("red"))
        self.resume()

    def search(self, title, text, result, *, hint=None):
        field = self.focused(*SEARCH, dialog=title)
        self.text(field, "")
        for i, letter in enumerate(text, 1):
            self.key("space" if letter == " " else letter)
            self.text(field, text[:i])
        self.control(*result, dialog=title, hint=hint)
        self.key("Tab")
        return self.focused(*result, dialog=title, hint=hint)

    def shortcut(self):
        self.grab(*OPEN)
        self.key(SHIFT, "Tab")
        self.focused(*LAUNCHER)
        self.key(CTRL, SHIFT, "p")
        title = "命令面板"
        self.focused(*SEARCH, dialog=title)
        toggle = ("palette-toggle_pause", "播放 / 暂停")
        self.key("F6")
        self.focused(*toggle, dialog=title, hint="Space")
        self.key("F6")
        self.focused(*BACK, dialog=title)
        self.key(SHIFT, "F6")
        self.focused(*toggle, dialog=title)
        self.key(SHIFT, "Tab")
        settings = self.search(title, "settings", SETTINGS)
        self.click(settings)
        self.click(self.search("设置", "video shortcuts", VIDEO_KEYS))
        self.click(self.search("视频快捷键", "pause", BINDING, hint="Space"))
        self.focused(*SEARCH, dialog=EDITOR)
        self.key("Tab")
        record = self.focused(*RECORD, dialog=EDITOR)
        previous = None
        for attempt in range(2):
            self.click(record)
            self.focused("palette-review", "录制快捷键", DOCUMENT, dialog="录制快捷键")
            self.key("F6")
            self.focused("palette-cancel", "取消", dialog="录制快捷键")
            self.key(SHIFT, "F6")
            self.focused("palette-review", "录制快捷键", DOCUMENT, dialog="录制快捷键")
            self.key("F10")
            review = "预览快捷键更改"
            self.focused("palette-review", review, DOCUMENT, dialog=review)
            self.key(SHIFT, "Tab")
            apply = self.focused("palette-apply", "确认应用", dialog=review)
            if attempt == 0:
                previous = apply
                self.key("Escape")
                self.focused(*RECORD, dialog=EDITOR)
                self.key("Escape")
                self.click(self.focused(*BINDING, dialog="视频快捷键", hint="Space"))
                self.focused(*SEARCH, dialog=EDITOR)
                self.key("Tab")
            else:
                self.retired(previous)
                self.click(apply)
            record = self.focused(*RECORD, dialog=EDITOR)
        self.control(None, "已应用到当前窗口。", STATUS, dialog=EDITOR)
        self.key("Escape")
        self.focused(*BINDING, dialog="视频快捷键", hint="F10")
        self.key("Escape")
        self.focused(*VIDEO_KEYS, dialog="设置")
        self.key("Escape")
        self.focused(*SETTINGS, dialog=title)
        self.retired(settings)
        self.key(SHIFT, "Tab")
        self.text(self.focused(*SEARCH, dialog=title), "settings")
        self.key("Escape")
        self.focused(*LAUNCHER)
        self.resume(shortcut=True)

    def help(self):
        launcher = ("help-feedback", "帮助与反馈")
        self.grab(*launcher)
        self.key("Return")
        self.focused(*SEARCH, dialog="帮助与入门")
        self.key("Tab")
        self.click(self.focused("palette-feedback", "离线反馈", dialog="帮助与入门"))
        self.control("feedback-cancel", "关闭", dialog="帮助与离线反馈")
        field = self.focused("feedback-field", "反馈内容", ENTRY, dialog="帮助与离线反馈")
        self.text(field, "")
        self.key("Escape")
        self.focused(*launcher)
        self.retired(field)

    def queue(self):
        first = ("input-status", "1/2  已选媒体  " + FIRST, STATUS)
        next_item = ("input-next", "下一项")
        self.control(*first)
        self.grab(*next_item)
        self.key("Right")
        self.control("input-status", "2/2  待选媒体  " + SECOND, STATUS)
        self.focused(*next_item)
        self.slider("position", 1.5)
        self.key("Tab")
        pending = self.focused("input-play", "播放")
        self.key("Left")
        self.focused(*next_item)
        self.control(*first)
        self.retired(pending)
        self.wait("unchanged first video", lambda: self.display.visible("red"))
        for key, status, color in [
            ("Page_Down", ("input-status", "2/2  已选媒体  " + SECOND, STATUS), "blue"),
            ("Page_Up", first, "red"),
        ]:
            volume = self.slider("volume", 37)
            play = self.control("transport", "播放")
            self.key(key)
            self.control(*status)
            self.pause()
            self.retired(play)
            self.retired(volume)
            self.control("transport", "播放")
            self.slider("volume", 37)
            self.slider("position", 1.5, write=True)
            self.wait(color + " plate after queue switch", lambda: self.display.visible(color))


def run(binary, session):
    if sys.platform != "linux" or session not in ("linux-x11", "linux-wayland"):
        raise RuntimeError("Linux AT-SPI requires a Linux host and a supported session")
    for tool in ["Xvfb", "dbus-daemon"] + (["weston"] if session == "linux-wayland" else []):
        if not shutil.which(tool):
            raise RuntimeError("Linux AT-SPI needs " + tool)
    binary = binary.resolve(strict=True)
    override = os.environ.get("MPV_LIB_DIR")
    with tempfile.TemporaryDirectory(prefix="iris-atspi-", dir="/tmp") as temp:
        root = Path(temp).resolve()
        clips = inputs(root)
        with desktop(root, session) as (display, env):
            try:
                address = accessibility_address(env["DBUS_SESSION_BUS_ADDRESS"])
            except BusError as error:
                raise RuntimeError(f"cannot activate private at-spi2-core service ({error})") from None
            env = linux_player_environment(binary, env, override)
            with closing(Bus(address)) as bus, child([binary, *clips], root, env) as player:
                probe = Probe(player, display, bus)
                profiles = list(root.glob("iris-next-dev-*"))
                if len(profiles) != 1 or not (profiles[0] / "session.lock").is_file():
                    raise RuntimeError("missing or ambiguous isolated Iris profile")
                for step in (probe.seek, probe.shortcut, probe.help, probe.queue, probe.shutdown):
                    print(f"{session} AT-SPI checking {step.__name__}", flush=True)
                    step()
            if any(root.glob("iris-next-dev-*")):
                raise RuntimeError("unreleased temporary Iris profile")
    print(f"Verified {session} AT-SPI on a virtual display. Orca and IME still require separate checks.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True, help="ordinary Iris Next build")
    parser.add_argument("--session", choices=["linux-x11", "linux-wayland"], required=True)
    args = parser.parse_args()
    try:
        run(args.bin, args.session)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Linux AT-SPI launch or cleanup failed ({type(error).__name__})")
