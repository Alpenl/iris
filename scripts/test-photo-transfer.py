#!/usr/bin/env python3
"""Verify real photo commands using a disposable devtools profile and an independent receiver."""
import argparse
from contextlib import nullcontext
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import struct
import sys
import tempfile
import uuid
import zlib

from photo_transfer_receivers import EXPECTED, SIGNATURE, authorized_desktop, receiver, verify_png
from run_evidence import file_sha256, record_run

ROOT = Path(__file__).resolve().parents[1]
PIPELINE = runpy.run_path(str(ROOT / "scripts/test-photo-pipeline.py"))
UI = PIPELINE["UI"]
check, click, interaction, key, reply, wait = (UI[k] for k in ("check", "click", "interaction", "key", "reply", "wait"))
RECEIVERS = {"macos": "NSImage+NSURL", "windows": "CF_DIBV5+CF_HDROP"}
SENTINEL = b"IRIS_SYNTHETIC_PRIVATE_259!\0"


def oriented_png():
    """EXIF 6, synthetic artist, 0N/0E GPS, transparent and half-transparent pixels."""
    def entry(tag, kind, count, value):
        return struct.pack("<HHII", tag, kind, count, value)

    gps = 50 + len(SENTINEL)
    coords = gps + 54
    tags = (b"II*\0\x08\0\0\0\x03\0" + entry(0x112, 3, 1, 6) + entry(0x13b, 2, len(SENTINEL), 50)
            + entry(0x8825, 4, 1, gps) + bytes(4) + SENTINEL + b"\x04\0" + entry(1, 2, 2, ord("N"))
            + entry(2, 5, 3, coords) + entry(3, 2, 2, ord("E")) + entry(4, 5, 3, coords + 24)
            + bytes(4) + struct.pack("<II", 0, 1) * 6)
    rows = bytes((0, 255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255,
                  0, 255, 255, 0, 128, 0, 0, 0, 0, 0, 255, 255, 255))
    chunk = UI["ui"]["_png_chunk"]
    return (SIGNATURE + chunk(b"IHDR", struct.pack(">IIBBBBB", 3, 2, 8, 6, 0, 0, 0))
            + chunk(b"eXIf", tags) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))


def verify_observations(data, platform=None):
    """Reject partial checks, extra fields, type coercion and cross-platform substitutions."""
    if not isinstance(data, dict) or data.get("receiver") not in RECEIVERS.values():
        raise ValueError("missing independent receiver")
    digest = hashlib.sha256(EXPECTED).hexdigest()
    expected = {
        "receiver": data["receiver"] if platform is None else RECEIVERS.get(platform),
        "image_rgba": digest, "screenshot_rgba": digest, "file_references": 1,
        "matched": [2, 1, 2], "copied": [2, 1, 2, 1], "renamed": [1, 1, 2, 0], "failed": [0, 0, 0, 1],
        "originals_unchanged": True, "existing_preserved": True, "replacement_blocked": True,
        "private_controls": [False, False],
    }
    if json.dumps(data, sort_keys=True, allow_nan=False) != json.dumps(expected, sort_keys=True):
        raise ValueError("invalid photo transfer observations")


def controls(session):
    state = json.loads(reply(session, "photo-transfer"))
    check(isinstance(state, dict), "missing isolated transfer route. Use a devtools build.")
    return state


def menu(session, name):
    """Wait for actual dispatch on Windows and confirm focus before every Enter."""
    size = session.query_ui_json()["window"]
    def closed(row):
        return row["focus"] == "closed" and row["rendered_menu"] is False

    check(closed(controls(session)), "previous context menu is still open")
    result = reply(session, f"right-click {size['w'] * .56:.1f} {size['h'] * .43:.1f}")
    check(result != "failed", "context menu click not delivered")
    wait(lambda: controls(session), lambda row: row["focus"] != "closed" and row["rendered_menu"] is True,
         "context menu hit targets")
    key(session, "home")
    for _ in range(16):
        row = controls(session)
        check(row["active"] and row["focus"] not in ("closed", "none"), "missing menu focus")
        if row["focus"] == name:
            key(session, "enter")
            # A rejected copy can finish before the previous hit targets
            # disappear. Do not send the next click into the old menu.
            wait(lambda: controls(session), closed, "context menu dismissal")
            return
        key(session, "down")
    raise AssertionError(f"missing {name} action")


def toast(session, message):
    wait(lambda: message in session.query_ui_line(), bool, message, timeout=15)


def export(session):
    menu(session, "export")

    def counts():
        found = re.search(r"Copied (\d+) photos? · (\d+) renamed · (\d+) failed", session.query_ui_line())
        return list(map(int, found.groups())) if found else None

    return wait(counts, bool, "committed export report", timeout=20)


def matching_count(session, expected):
    def matches():
        ui = interaction(session)["photo_culling"]
        return ui["matches"] if ui and ui["filter"] and not ui["busy"] else None

    return wait(matches, lambda n: n == expected, f"{expected} matching local photo(s)")


def filter_photos(session, name, expected):
    key(session, "i")
    wait(lambda: bool(session.query_ui_json()["bounds"]["info"]), bool, "open details")
    renders = session.query_ui_json()["renders"]
    check(reply(session, "scroll-info-end") == "true", "details did not open")
    wait(lambda: session.query_ui_json()["renders"], lambda value: value > renders, "details layout")
    button = wait(lambda: interaction(session)["photo_culling"]["controls"].get(name), bool, name)
    click(session, button)
    count = matching_count(session, expected)
    key(session, "i")
    wait(lambda: not session.query_ui_json()["bounds"]["info"], bool, "close details")
    return count


def exercise(session, board, root, inputs, release):
    reply(session, "focus-window 0")
    session.resize(1100, 820)
    target = inputs["oriented.png"]
    PIPELINE["opened"](session, target)
    ready = wait(lambda: controls(session), lambda v: v["active"] and v["copy"] and v["export"],
                 "active isolated window")
    check(ready["debug"] is not release, "binary debug assertions disagree with the requested build mode")
    data = {"receiver": board.name}
    for action, message, field in [("image", "Image copied", "image_rgba"),
                                   ("file", "File copied", "file_references")]:
        before = board.revision()
        menu(session, action)
        # The native receiver and app must agree on a new transfer. Report
        # only known outcomes, never arbitrary UI text or clipboard content.
        def published():
            line = session.query_ui_line()
            for failure in ("Clipboard unavailable", "Copy failed. Check the original photo.",
                            "Copy failed. Clipboard changed or unavailable."):
                if failure in line:
                    raise AssertionError(f"{action} reported {failure} (initial revision zero={before == 0})")
            return {"confirmed": message in line, "changed": board.revision() != before,
                    "active": controls(session)["active"]}

        wait(published, lambda row: row["changed"] and row["confirmed"], f"clipboard {action}")
        data[field] = board.receive(action, before, session.proc.pid)

    menu(session, "screenshot")
    toast(session, "Screenshot saved")
    shots = list((root / "Screenshots").iterdir())
    check(len(shots) == 1 and shots[0].suffix == ".png", "unexpected screenshot files")
    data["screenshot_rgba"] = verify_png(shots[0].read_bytes())

    out = root / "Export"
    second = inputs["second.png"]
    expected = {inputs["existing.png"]}
    reports = []

    def export_only(*copies):
        reports.append(export(session))
        expected.update(out / name for _, name in copies)
        check(set(out.iterdir()) == expected, "wrong export set or temporary output left behind")
        for original, name in copies:
            copy = out / name
            check(copy.read_bytes() == original.read_bytes() and not copy.samefile(original),
                  "export must be a byte-for-byte independent copy")

    data["matched"] = [filter_photos(session, "rating-filter-1", 2)]
    export_only((target, f"{target.stem} (2).png"), (second, second.name))
    # The hidden current photo remains visible in the viewer. Export must
    # use the filtered selection, then include the photo again after undo.
    key(session, "shift-x")
    toast(session, "Rejected. Original kept")
    data["matched"].append(filter_photos(session, "hide-rejected-0", 1))
    export_only((second, "second (2).png"))
    key(session, f"{UI['MOD']}-z")
    data["matched"].append(matching_count(session, 2))
    export_only((target, f"{target.stem} (3).png"), (second, "second (3).png"))

    # An equal-size, byte-identical replacement is nevertheless a new file.
    # Only the disposable duplicate is swapped; watched inputs are immutable.
    stale = root / "Other" / "stale.png"
    stale.parent.mkdir()
    stale.write_bytes(target.read_bytes())
    stable = stale.with_name("stable.png")
    stable.write_bytes(second.read_bytes())
    PIPELINE["opened"](session, stale)
    replacement = stale.with_suffix(".part")
    replacement.write_bytes(target.read_bytes())
    replacement.replace(stale)
    before = board.revision()
    menu(session, "image")
    toast(session, "Copy failed. Check the original photo.")
    data["replacement_blocked"] = board.revision() == before
    export_only((stable, stable.name))
    data["copied"], data["renamed"], data["failed"] = map(list, zip(*reports, strict=True))

    key(session, f"{UI['MOD']}-shift-n")
    wait(lambda: interaction(session)["privacy"], bool, "private mode")
    private = controls(session)
    data["private_controls"] = [private["copy"], private["export"]]
    check(board.revision() == before, "a failed or private action changed the clipboard")
    return data


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--allow-desktop", action="store_true", help="Allow a real window with a disposable profile")
    parser.add_argument("--release", action="store_true", help="Require a release devtools executable")
    parser.add_argument("--standalone", action="store_true", help="Validate locally without publishing a receipt")
    args = parser.parse_args()
    try:
        UI["require_frozen_checkout"]("test-photo-transfer.py")
    except ValueError as error:
        parser.error(str(error))
    if not authorized_desktop(args.allow_desktop, sys.platform, os.environ):
        parser.error("Requires --allow-desktop on macOS or a dedicated GitHub-hosted Windows runner.")
    binary = args.bin.resolve(strict=True)
    nonce = str(uuid.uuid4()).upper()
    result = ROOT / "target/v2-contracts/photo-transfer.json"
    profile = tempfile.TemporaryDirectory(prefix=f"iris-transfer-{nonce}-",
                                          dir="/tmp" if sys.platform == "darwin" else None)
    receipt = nullcontext() if args.standalone else record_run(
        ROOT, {"photo-transfer": result}, "release" if args.release else "debug")
    with profile as directory, receipt as run:
        root = Path(directory).resolve()
        album = root / "Album"
        album.mkdir()
        (root / "Export").mkdir()
        (root / "settings.conf").write_text("locale = en\nscreenshot_format = png\n", encoding="utf-8")
        oriented = album / "A 挑片 50% #🪴.png"
        oriented.write_bytes(oriented_png())
        png = UI["ui"]["write_synthetic_test_png"]
        inputs = {"oriented.png": oriented, "second.png": png(album / "second.png", 120, 90),
                  "excluded.png": png(album / "excluded.png", 160, 80),
                  "existing.png": png(root / "Export" / oriented.name, 80, 60)}
        marks = {inputs["excluded.png"].as_uri(): {"rating": 4, "color": None, "markers": {}}}
        (root / "annotations.json").write_text(json.dumps(marks), encoding="utf-8")
        watch = run.watch if run else file_sha256
        executable = watch(binary)
        fixtures = {key: watch(path) for key, path in inputs.items()}
        with (receiver(root, nonce, oriented, args.allow_desktop) as board,
              UI["IrisHarnessSession"](binary, timeout=20, profile=profile) as session):
            data = exercise(session, board, root, inputs, args.release)
            UI["close_last_window"](session, "photo-transfer")
        data["originals_unchanged"] = (set(album.iterdir()) == {p for p in inputs.values() if p.parent == album}
                                       and all(file_sha256(p) == fixtures[k] for k, p in inputs.items() if p.parent == album))
        data["existing_preserved"] = file_sha256(inputs["existing.png"]) == fixtures["existing.png"]
        verify_observations(data, "windows" if sys.platform == "win32" else "macos")
        if run:
            run.passed("photo-transfer", {"observations": data, "fixtures": fixtures,
                                         "executable_sha256": executable}, executable, fixtures)
    print(json.dumps(data, indent=2))


if __name__ == "__main__":
    main()
