"""Read back the ordinary Linux Iris gallery on private X11 or nested Weston.

The album is entirely synthetic. Each run checks a single player's AT-SPI
tree, native actions and visible photo bands. No login session is used.
"""

import argparse
from contextlib import closing, contextmanager
from itertools import groupby
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
try:
    import probe_linux_atspi as ax
    from probe_gallery_uia import album_files, make_album
    from probe_linux_session import Bus, child, desktop
    from probe_native_window import linux_player_environment
finally:
    del sys.path[0]


# AT-SPI wire roles and states, including Linux's separate toggle role.
IMAGE, ITEM, TOGGLE, LIST = 27, 32, 62, 98
HORIZONTAL, PRESSED, SELECTABLE, SELECTED, VERTICAL = (1 << bit for bit in (14, 20, 22, 23, 29))
READY = ax.ENABLED | ax.SENSITIVE | ax.SHOWING | ax.VISIBLE
SHOW = ("tools", "展开右栏")
HIDE = ("tools", "收起右栏")
MENU = ("gallery-more", "列表选项")
SWITCH = ("gallery-filmstrip", "胶片条")
GRIP = ("tools-width", "内容栏宽度", ax.SLIDER)
ZOOM = ("photo-in", "放大")
OUT = ("photo-out", "缩小")
FIT = ("photo-fit", "适应窗口")
ACTUAL = ("photo-actual", "切换实际大小")
KEEP = ("photo-keep", "翻页保持缩放和位置")
NAMES = {1: "clip.y4m", 2: "a.png", 3: "b.png", 4: "a.png", 398: "p398.png"}
SESSIONS = ("linux-x11", "linux-wayland")


def label(index, current):
    text = "影音，clip.y4m" if index == 1 else "图片，" + NAMES[index] + "，缩略图已就绪"
    return ("当前目标，" if index == current else "") + text


def selection(tree, strip):
    lists = [n for n in tree.nodes.values() if n.role == LIST]
    if len(lists) > 1:
        raise RuntimeError("more than one list exposed")
    if not lists:
        return None
    container = lists[0]
    title, direction, limit = ("胶片条", HORIZONTAL, 11) if strip else ("图库项目", VERTICAL, 64)
    if (container.name != title or container.state & (HORIZONTAL | VERTICAL) != direction
            or container.state & (READY | ax.FOCUSABLE) != READY | ax.FOCUSABLE
            or ax.ATSPI + "Selection" not in container.interfaces):
        return None
    rows = [n for n in tree.nodes.values() if n.role == ITEM and n.parent == container.path]
    selected = [n for n in rows if n.state & SELECTED]
    if len(rows) > limit or len(selected) > 1:
        raise RuntimeError("unbounded gallery or multiple selections")
    if not selected:
        return None
    row = selected[0]
    if (tree.focus != row.path or row.state & (READY | SELECTABLE) != READY | SELECTABLE
            or ax.ATSPI + "Action" not in row.interfaces):
        return None
    return container, row


LINES = 12


def tint(pixel):
    red, green, blue = (pixel >> 16) & 255, (pixel >> 8) & 255, pixel & 255
    if min(red, blue) >= 175 and green <= 80:
        return "magenta"
    if max(red, blue) <= 80 and green >= 175:
        return "green"
    return None


def band(rows, inverse, percent):
    # At 1:1 the fixture has a 480-pixel-wide magenta band. The inverse
    # photo has a green one. A card in the list is 72 pixels high, so a photo
    # needs more adjacent sample lines than that.
    expected = "green" if inverse else "magenta"
    low, high = {None: (72, 152), 100: (464, 496), 119: (552, 592)}[percent]
    consecutive = [0, 0]
    seen = False
    for row in rows:
        longest = [0, 0]
        for color, group in groupby(row, tint):
            if color:
                index = int(color != expected)
                longest[index] = max(longest[index], 8 * sum(1 for _ in group))
        for i, ok in enumerate((low <= longest[0] <= high, longest[1] >= 72)):
            consecutive[i] = consecutive[i] + 1 if ok else 0
        if consecutive[1] >= LINES:
            return False
        seen |= consecutive[0] >= LINES
    return seen


def visible(display, inverse, percent):
    if not display.active():
        return False
    # Use the private framebuffer only. Weston may place the window off
    # center. Never record or log the surface or any image data.
    image = display.image(display.display, display.root, 0, 0, 1366, 900, -1, 2)
    if not image:
        raise RuntimeError("private framebuffer unavailable")
    try:
        rows = ([display.pixel(image, x, y) for x in range(4, 1366, 8)] for y in range(4, 900, 8))
        return band(rows, inverse, percent)
    finally:
        display.destroy(image)


class Gallery(ax.Probe):
    strip = False

    def row(self, index, expected):
        identity = "photo-filmstrip" if self.strip else "gallery-list"

        def read():
            pair = selection(self.snapshot(), self.strip)
            if not pair:
                return None
            box, item = pair
            if (item.name != expected or self.property(box, "Accessible", "AccessibleId") != identity
                    or self.property(item, "Accessible", "AccessibleId") != f"gallery-option-{index}"
                    or self.property(box, "Selection", "NSelectedChildren") != 1
                    or self.call(box, "Selection", "GetSelectedChild", "(so)", "(0,)") != (self.owner, item.path)
                    or self.call(item, "Action", "GetName", "s", "(0,)") != "click"):
                return None
            return item

        item = self.wait(f"{identity} row {index} focus and selection", read)
        self.focus = item.path
        return item

    def selected(self, index, current):
        item = self.row(index, label(index, current))
        self.control("input-status", f"{current}/398  已选媒体  {NAMES[current]}", ax.STATUS)
        return item

    def special(self, identity, name, role, *, pressed=None, focus=False):
        def read():
            tree = self.snapshot()
            matches = [n for n in tree.nodes.values() if n.role == role
                       and self.property(n, "Accessible", "AccessibleId") == identity]
            if len(matches) > 1:
                raise RuntimeError("duplicate native gallery identity")
            if not matches:
                return None
            node = matches[0]
            if node.name != name or node.state & READY != READY or (focus and tree.focus != node.path):
                return None
            if role == TOGGLE and (
                    not node.state & ax.FOCUSABLE or bool(node.state & PRESSED) != pressed
                    or ax.ATSPI + "Action" not in node.interfaces
                    or self.call(node, "Action", "GetName", "s", "(0,)") != "click"):
                return None
            return node

        node = self.wait(identity + " native state", read)
        if focus:
            self.focus = node.path
        return node

    def set_keep(self, value):
        old = self.special(*KEEP, TOGGLE, pressed=not value)
        self.guard(old)
        if not self.call(old, "Action", "DoAction", "b", "(0,)"):
            raise RuntimeError("keep-view action rejected")
        self.special(*KEEP, TOGGLE, pressed=value)

    def picture(self, index, percent):
        image = self.special("photo-image", "图片，480 × 2400 像素", IMAGE)
        if percent:
            self.control("photo-scale", f"缩放比例 {percent}%", ax.STATUS)
        self.special(*FIT, TOGGLE, pressed=percent is None)
        self.special(*ACTUAL, TOGGLE, pressed=percent == 100)
        self.wait("visible photo color and width", lambda: visible(self.display, index == 3, percent))
        self.guard()
        return image

    def select_duplicate(self):
        # Select by the live child index. The public occurrence number 4
        # is not necessarily its index within this virtualized projection.
        item = self.special("gallery-option-4", label(4, 3), ITEM)
        tree = self.guard(item)
        box = tree.nodes[item.parent]
        if box.role != LIST or item.state & SELECTED or not item.state & SELECTABLE:
            raise RuntimeError("missing distinct selectable occurrence")
        index = self.call(item, "Accessible", "GetIndexInParent", "i")
        if (index < 0 or self.call(box, "Accessible", "GetChildAtIndex", "(so)", f"({index},)")
                != (self.owner, item.path)):
            raise RuntimeError("virtual row moved before selection")
        self.guard(item)
        if not self.call(box, "Selection", "SelectChild", "b", f"({index},)"):
            raise RuntimeError("AT-SPI selection rejected")
        self.focus = None
        self.selected(4, 3)
        self.picture(3, 100)

    def sidebar(self):
        paused = self.pause()
        self.grab(*SHOW)
        self.click(self.focused(*SHOW))
        self.selected(1, 1)
        self.key("F6")
        self.focused(*HIDE)
        self.key("F6")
        self.selected(1, 1)
        self.key("Down")
        old = self.selected(2, 1)
        self.key("End")
        self.selected(398, 1)
        self.key("Home")
        self.selected(1, 1)
        self.key("Down")
        self.selected(2, 1)
        self.retired(old)
        if self.control("transport", "播放").path != paused.path:
            raise RuntimeError("browsing replaced paused media")
        self.key("Return")
        row = self.selected(2, 2)
        self.picture(2, None)
        self.retired(paused)
        return row

    def zoom(self):
        self.grab(*OUT)
        self.key("Tab")
        zoom = self.focused(*ZOOM)
        self.key("Tab")
        self.special(*FIT, TOGGLE, pressed=True, focus=True)
        self.key("Tab")
        self.special(*ACTUAL, TOGGLE, pressed=False, focus=True)
        self.key("Return")
        self.picture(2, 100)
        current = self.control(*ZOOM)
        if current.path != zoom.path:
            raise RuntimeError("zoom button replaced within one photo")
        self.click(current)
        self.picture(2, 119)
        self.grab(*OUT)
        self.key("Return")
        image = self.picture(2, 100)
        self.set_keep(True)
        return zoom, image

    def switch(self):
        self.grab(*GRIP)
        grip = self.focused(*GRIP)
        if (self.property(grip, "Value", "MinimumValue") != 320.
                or self.property(grip, "Value", "MaximumValue") < 352.):
            raise RuntimeError("wrong gallery resize limits")
        self.guard(grip)
        self.set_value(grip, 336)
        self.wait("gallery width after SetValue", lambda: self.property(grip, "Value", "CurrentValue") == 336.)
        # The column stands at the right, so Left makes it wider.
        self.key("Right")
        self.wait("gallery width after Right", lambda: self.property(grip, "Value", "CurrentValue") == 320.)
        self.key("Left")
        self.wait("gallery width after Left", lambda: self.property(grip, "Value", "CurrentValue") == 336.)
        self.key("Left")
        self.wait("gallery width after second Left", lambda: self.property(grip, "Value", "CurrentValue") == 352.)
        self.grab(*MENU)
        self.click(self.focused(*MENU))
        # A menu closes on Escape and gives the focus back to its button.
        self.focused("gallery-open-file", "打开文件", dialog="列表选项")
        self.key("Escape")
        self.click(self.focused(*MENU))
        self.focused("gallery-open-file", "打开文件", dialog="列表选项")
        self.click(self.control(*SWITCH, dialog="列表选项"))
        self.strip = True
        self.selected(2, 2)
        return grip

    def exercise(self):
        print("Checking sidebar focus and virtual rows", flush=True)
        row = self.sidebar()
        print("Checking same-photo zoom controls and pixels", flush=True)
        zoom, image = self.zoom()
        grip = self.switch()
        self.retired(row)
        self.retired(grip)
        self.key("Right")
        self.selected(3, 2)
        self.picture(2, 100)
        self.key("Return")
        self.selected(3, 3)
        current = self.picture(3, 100)
        if current.path == image.path or image.path in self.guard().nodes:
            raise RuntimeError("previous photo identity reused")
        ax.require_retired(lambda: self.property(image, "Accessible", "Name"))
        self.retired(zoom)
        print("Checking duplicate occurrence selection and restored focus", flush=True)
        keep = self.special(*KEEP, TOGGLE, pressed=True)
        self.select_duplicate()
        self.key("Return")
        self.selected(4, 4)
        self.picture(4, 100)
        self.retired(keep)
        # These two rows refer to exactly the same file. Opening the other
        # occurrence still creates a fresh control lifetime and resets zoom.
        old_zoom = self.control(*ZOOM)
        self.set_keep(False)
        self.key("Left")
        self.selected(3, 4)
        self.key("Left")
        self.selected(2, 4)
        self.picture(4, 100)
        self.key("Return")
        self.selected(2, 2)
        self.picture(2, None)
        self.control(*ZOOM)
        self.retired(old_zoom)
        self.special(*KEEP, TOGGLE, pressed=False)
        self.key("F6")
        self.focused(*SHOW)
        self.key("F6")
        self.selected(2, 2)
        self.key("End")
        end = self.selected(398, 2)
        self.key("Escape")
        self.click(self.focused(*SHOW))
        self.strip = False
        self.selected(398, 2)
        self.retired(end)
        restored = self.control(*GRIP)
        if self.property(restored, "Value", "CurrentValue") != 352.:
            raise RuntimeError("sidebar width lost across filmstrip")
        self.key("Escape")
        self.focused(*SHOW)
        self.retired(restored)
        self.picture(2, None)
        self.shutdown()


def shutdown_phase(stream):
    # Inspect only the final complete line. Never forward paths, panic text,
    # environment details or arbitrary player output to CI.
    end = stream.seek(0, os.SEEK_END)
    start = max(0, end - 128)
    stream.seek(start)
    tail = stream.read(128)
    if start:
        tail = tail.partition(b"\n")[2]
    line = tail.split(b"\n")[-2] if tail.endswith(b"\n") else b""
    return {
        b"iris-next-dev: window shutdown interrupted": "window-interrupted",
        b"iris-next-dev: window shutdown failed": "window-failed",
        b"iris-next-dev: plugin shutdown interrupted": "plugin-interrupted",
        b"iris-next-dev: plugin shutdown failed": "plugin-failed",
        b"iris-next-dev: profile shutdown interrupted": "profile-interrupted",
        b"iris-next-dev: profile shutdown failed": "profile-failed",
        b"iris-next-dev: temporary session ownership changed": "session-owner",
        b"iris-next-dev: temporary profile cleanup failed": "session-cleanup",
        b"iris-next-dev: session cleanup failed": "session-failed",
    }.get(line, "unknown")


@contextmanager
def gallery_player(command, root, env, session):
    # An anonymous file avoids blocking a verbose player on an unread pipe.
    with tempfile.TemporaryFile(dir=root) as errors, child(command, root, env, stderr=errors) as player:
        try:
            yield player
        except ax.ShutdownFailure as error:
            detail = f" phase={shutdown_phase(errors)}" if error.code == 1 else ""
            raise RuntimeError(f"{session} {error}{detail}") from None


def run(binary, session):
    if sys.platform != "linux" or session not in SESSIONS:
        raise RuntimeError("gallery probe requires a Linux virtual desktop")
    for tool in ["Xvfb", "dbus-daemon"] + (["weston"] if session == "linux-wayland" else []):
        if not shutil.which(tool):
            raise RuntimeError("missing required program " + tool)
    binary = binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="iris-gallery-", dir="/tmp") as folder:
        root = Path(folder).resolve()
        paths = make_album(root)
        before = album_files(root)
        with desktop(root, session) as (display, env):
            address = ax.accessibility_address(env["DBUS_SESSION_BUS_ADDRESS"])
            env = linux_player_environment(binary, env, os.environ.get("MPV_LIB_DIR"))
            with (closing(Bus(address)) as bus,
                  gallery_player([binary, "--", *paths], root, env, session) as player):
                probe = Gallery(player, display, bus)
                profiles = list(root.glob("iris-next-dev-*"))
                if len(profiles) != 1 or not (profiles[0] / "session.lock").is_file():
                    raise RuntimeError("missing or ambiguous Iris profile")
                probe.exercise()
            if any(root.glob("iris-next-dev-*")):
                raise RuntimeError("temporary Iris profile not removed")
            if album_files(root) != before:
                raise RuntimeError("input album changed during gallery probe")
    print("Verified Linux gallery on", session, "virtual display. Orca still needs separate testing.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--bin", type=Path, required=True, help="ordinary Linux Iris executable")
    parser.add_argument("--session", choices=SESSIONS, required=True)
    args = parser.parse_args()
    try:
        run(args.bin, args.session)
    except RuntimeError as error:
        sys.exit(str(error))
    except (OSError, subprocess.SubprocessError) as error:
        sys.exit(f"Linux gallery launch or cleanup failed ({type(error).__name__})")
