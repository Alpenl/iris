#!/usr/bin/env python3
"""Regenerate Resources/dmg/template.dmg, the macOS installer window without Iris.app.

Finder finds the window background through a bookmark that records the volume's identity and
file numbers, so a layout file cannot be moved to a newly created volume. Packaging therefore
copies Iris.app into this committed image, and release runners need neither Finder automation
nor extra packages. Run this on macOS after editing background.svg, AppIcon.icns or the
positions below, then open a packaged image in Finder to check the result:

    python3.12 -m venv /tmp/dmg-layout
    /tmp/dmg-layout/bin/pip install ds_store==1.3.1 mac_alias==2.2.2
    /tmp/dmg-layout/bin/python -B scripts/release/dmg_layout.py
"""
from pathlib import Path
import shutil
import subprocess
import tempfile

from ds_store import DSStore
from mac_alias import Alias, Bookmark

RESOURCES = Path(__file__).resolve().parents[2] / "Resources"
LAYOUT = RESOURCES / "dmg"
MOUNT = Path("/Volumes/Iris")
# Room for Iris.app. Unused space compresses away.
CAPACITY = "512m"
WIDTH, HEIGHT, TITLE_BAR = 640, 400, 28
ICON_SIZE = 128
POSITIONS = {
    "Iris.app": (170, 205),
    "Applications": (470, 205),
    # Below the window for people who show hidden files.
    ".background": (170, 600),
    ".VolumeIcon.icns": (470, 600),
}
# FinderInfo for a volume root with only kHasCustomIcon (0x0400) set.
VOLUME_ICON_FINDER_INFO = "0000000000000000" "0400" + "00" * 22


def run(*args):
    subprocess.run([str(arg) for arg in args], check=True, stdout=subprocess.DEVNULL)


def render_background(work: Path, output: Path) -> None:
    svg = (LAYOUT / "background.svg").read_text(encoding="utf-8")
    size = f'width="{WIDTH}" height="{HEIGHT}">'
    if svg.count(size) != 1:
        raise SystemExit(f"background.svg must declare its root size as {size}")
    images = []
    for scale in (1, 2):
        # sips draws an SVG at its declared size and --resampleWidth only stretches that
        # bitmap, which blurs the text. Declare the target size so it draws at full detail.
        source, image = work / f"background@{scale}x.svg", work / f"background@{scale}x.png"
        source.write_text(svg.replace(size, f'width="{WIDTH * scale}" height="{HEIGHT * scale}">'),
                          encoding="utf-8")
        run("sips", "-s", "format", "png", source, "--out", image)
        run("sips", "-s", "dpiWidth", 72 * scale, "-s", "dpiHeight", 72 * scale, image)
        images.append(image)
    run("tiffutil", "-cathidpicheck", *images, "-out", output)


def write_layout() -> None:
    background = MOUNT / ".background/background.tiff"
    with DSStore.open(str(MOUNT / ".DS_Store"), "w+") as store:
        store["."]["vSrn"] = ("long", 1)
        store["."]["bwsp"] = {
            "WindowBounds": f"{{{{200, 200}}, {{{WIDTH}, {HEIGHT + TITLE_BAR}}}}}",
            "ContainerShowSidebar": False, "ShowPathbar": False, "ShowSidebar": False,
            "ShowStatusBar": False, "ShowTabView": False, "ShowToolbar": False,
        }
        store["."]["icvl"] = ("type", b"icnv")
        store["."]["icvp"] = {
            "viewOptionsVersion": 1, "arrangeBy": "none", "iconSize": float(ICON_SIZE),
            "textSize": 13.0, "labelOnBottom": True, "showIconPreview": False,
            "showItemInfo": False, "gridOffsetX": 0.0, "gridOffsetY": 0.0, "gridSpacing": 100.0,
            "backgroundType": 2, "backgroundImageAlias": Alias.for_file(str(background)).to_bytes(),
            "backgroundColorRed": 1.0, "backgroundColorGreen": 1.0, "backgroundColorBlue": 1.0,
        }
        store["."]["pBBk"] = Bookmark.for_file(str(background))
        for name, position in POSITIONS.items():
            store[name]["Iloc"] = position


def main() -> None:
    # The background references record the mount path, so use the one users will see.
    if MOUNT.exists():
        raise SystemExit(f"Eject {MOUNT} first")
    with tempfile.TemporaryDirectory(prefix="iris-dmg-layout-") as directory:
        work = Path(directory)
        writable = work / "template.dmg"
        # HFS+ tolerates two Iris images sharing this template's volume identity.
        run("hdiutil", "create", "-volname", "Iris", "-size", CAPACITY, "-fs", "HFS+", writable)
        run("hdiutil", "attach", "-nobrowse", "-noautoopen", writable)
        try:
            (MOUNT / ".background").mkdir()
            render_background(work, MOUNT / ".background/background.tiff")
            (MOUNT / "Applications").symlink_to("/Applications")
            shutil.copyfile(RESOURCES / "AppIcon.icns", MOUNT / ".VolumeIcon.icns")
            run("xattr", "-wx", "com.apple.FinderInfo", VOLUME_ICON_FINDER_INFO, MOUNT)
            write_layout()
        finally:
            run("hdiutil", "detach", MOUNT)
        run("hdiutil", "convert", writable, "-format", "UDZO", "-ov", "-o", LAYOUT / "template.dmg")


if __name__ == "__main__":
    main()
