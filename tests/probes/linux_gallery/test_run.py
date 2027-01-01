"""Offline, synthetic gallery failures. No desktop or D-Bus connection."""

from contextlib import nullcontext
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch
import zlib

import run


OWNER = ":1.41"
ROOT = "/org/a11y/atspi/accessible/root"
BASE = "/org/a11y/atspi/accessible/4/"
FRAME, LIST, ITEM, OTHER = (BASE + str(i) for i in range(4))
READY = (1 << 8) | (1 << 24) | (1 << 25) | (1 << 30)
SELECTED = 1 << 23
FOCUSED = 1 << 12
LABEL = "图片，a.png，缩略图已就绪"


def node(path, parent, role, name="", flags=0, interfaces=()):
    return [(OWNER, path), (OWNER, ROOT), (OWNER, parent), 0, 0,
            tuple("org.a11y.atspi." + n for n in ("Accessible", *interfaces)),
            name, role, "", (flags, 0)]


def cache(strip=False):
    orientation = 1 << (14 if strip else 29)
    return [
        node(ROOT, ROOT, 75), node(FRAME, ROOT, 23, "Iris", 2),
        node(LIST, FRAME, 98, "胶片条" if strip else "图库项目", READY | orientation | 2048,
             ("Selection", "Component")),
        node(ITEM, LIST, 32, LABEL, READY | (1 << 22) | SELECTED | FOCUSED, ("Action", "Component")),
        node(OTHER, LIST, 32, LABEL, READY | (1 << 22), ("Action", "Component")),
    ]


def reader(rows):
    probe = run.Gallery.__new__(run.Gallery)
    probe.owner = OWNER
    probe.focus = None
    probe.snapshot = lambda: run.ax.Tree(OWNER, rows)

    def once(step, read):
        result = read()
        if not result:
            raise RuntimeError("missing " + step)
        return result

    probe.wait = once
    probe.property = Mock(side_effect=lambda n, interface, field: {
        "NSelectedChildren": 1, "AccessibleId": {
            LIST: "gallery-list", ITEM: "gallery-option-2", OTHER: "gallery-option-4"
        }[n.path],
    }[field])
    probe.call = Mock(side_effect=lambda _n, _itf, method, *_: {
        "GetName": "click", "GetSelectedChild": (OWNER, ITEM)
    }[method])
    return probe


class GalleryReadback(unittest.TestCase):
    def test_selected_occurrence_is_not_just_a_title_or_cache_flag(self):
        probe = reader(cache())
        self.assertEqual(probe.row(2, LABEL).path, ITEM)
        self.assertEqual(probe.focus, ITEM)
        with self.assertRaises(RuntimeError):
            probe.row(4, LABEL)
        with self.assertRaises(RuntimeError):
            probe.row(2, "当前目标，" + LABEL)
        for returned in ((OWNER, OTHER), (":1.42", ITEM)):
            probe.call.side_effect = lambda _n, _itf, method, *_: returned if method == "GetSelectedChild" else "click"
            with self.assertRaises(RuntimeError):
                probe.row(2, LABEL)

    def test_projection_requires_single_focus_orientation_and_live_selection(self):
        for strip in [False, True]:
            tree = run.ax.Tree(OWNER, cache(strip))
            self.assertEqual(run.selection(tree, strip)[1].path, ITEM)
            self.assertFalse(run.selection(tree, not strip))
        for index, field, value in [
            (2, 5, ("org.a11y.atspi.Accessible", "org.a11y.atspi.Component")),
            (3, 2, (OWNER, FRAME)),
            (3, 9, (READY | SELECTED | 1 << 22, 0)),
            (3, 9, (READY | FOCUSED | 1 << 22, 0)),
            (3, 9, (READY | SELECTED | FOCUSED, 0)),
            (3, 5, ("org.a11y.atspi.Accessible", "org.a11y.atspi.Component")),
        ]:
            rows = cache()
            rows[index][field] = value
            self.assertFalse(run.selection(run.ax.Tree(OWNER, rows), False))

    def test_projection_cannot_publish_multiple_selections_lists_or_all_398_rows(self):
        for strip, count in [(False, 65), (True, 12)]:
            rows = cache(strip)
            for i in range(2, count):
                rows.append(node(BASE + "x" + str(i), LIST, 32, LABEL, READY | (1 << 22)))
            with self.assertRaises(RuntimeError):
                run.selection(run.ax.Tree(OWNER, rows), strip)
        for fault in ["selection", "list"]:
            rows = cache()
            if fault == "selection":
                rows[-1][9] = (READY | SELECTED | 1 << 22, 0)
            else:
                rows.append(node(BASE + "x", FRAME, 98, "胶片条", READY))
            with self.assertRaises(RuntimeError):
                run.selection(run.ax.Tree(OWNER, rows), False)

    def test_select_child_uses_real_index_and_rechecks_before_one_action(self):
        for index, result in [(-1, None), (7, (OWNER, ITEM)), (7, (OWNER, OTHER))]:
            probe = reader(cache(True))
            probe.strip = True
            probe.property.side_effect = lambda node, *_: "gallery-option-4" if node.path == OTHER else "gallery-option-2"
            probe.guard = Mock(return_value=probe.snapshot())
            probe.selected = Mock()
            probe.picture = Mock()
            probe.call.side_effect = [index, result, True]
            if result == (OWNER, OTHER):
                probe.select_duplicate()
                self.assertEqual(probe.call.call_args.args[1:], ("Selection", "SelectChild", "b", "(7,)"))
                self.assertEqual(probe.call.call_count, 3)
                self.assertEqual(probe.guard.call_count, 2)
                probe.selected.assert_called_once_with(4, 3)
                probe.picture.assert_called_once_with(3, 100)
            else:
                with self.assertRaises(RuntimeError):
                    probe.select_duplicate()
                self.assertNotIn("SelectChild", [call.args[2] for call in probe.call.call_args_list])
                probe.selected.assert_not_called()

    def test_toggle_needs_pressed_state_and_keyboard_focus(self):
        controls = cache()[:2]
        controls.append(node(ITEM, FRAME, 62, "切换实际大小", READY | 2048 | FOCUSED | 1 << 20,
                             ("Component", "Action")))
        probe = reader(controls)
        probe.property.side_effect = None
        probe.property.return_value = "photo-actual"
        self.assertEqual(probe.special(*run.ACTUAL, 62, pressed=True, focus=True).path, ITEM)
        self.assertEqual(probe.focus, ITEM)
        with self.assertRaises(RuntimeError):
            probe.special(*run.ACTUAL, 62, pressed=False)
        controls[2][9] = (READY | 2048 | 1 << 20, 0)
        with self.assertRaises(RuntimeError):
            probe.special(*run.ACTUAL, 62, pressed=True, focus=True)
        controls.append(node(OTHER, FRAME, 62, "切换实际大小", READY | 2048, ("Action",)))
        with self.assertRaisesRegex(RuntimeError, "duplicate"):
            probe.special(*run.ACTUAL, 62, pressed=True)

    def test_retired_item_and_zoom_control_must_reject_actual_action(self):
        probe = reader(cache())
        old = probe.row(2, LABEL)
        probe.guard = Mock(return_value=probe.snapshot())
        with self.assertRaises(RuntimeError):
            probe.retired(old)
        probe.guard.return_value.nodes.pop(ITEM)
        for role in (32, 62, 43):
            prior = run.ax.Node(old.path, old.parent, role, old.name, "", old.interfaces, old.state)
            for error in ("NoReply", "UnknownInterface", "NameHasNoOwner"):
                probe.call.side_effect = run.ax.BusError("org.freedesktop.DBus.Error." + error)
                with self.assertRaises(RuntimeError):
                    probe.retired(prior)
            probe.call.side_effect = run.ax.BusError("org.freedesktop.DBus.Error.UnknownObject")
            probe.retired(prior)
            probe.call.assert_called_with(prior, "Action", "DoAction", "b", "(0,)")

    def test_shared_album_and_pixel_oracle_distinguish_real_width_color_and_occurrence(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            paths = run.make_album(root)
            self.assertEqual(len(paths), 398)
            before = run.album_files(root)
            self.assertEqual(len(before), 397)
            self.assertEqual([p.name for p in paths[:4]], ["clip.y4m", "a.png", "b.png", "a.png"])
            self.assertEqual(paths[-1].name, "p398.png")
            for slot in (2, 3):
                png = (root / paths[slot - 1]).read_bytes()
                pixels = zlib.decompress(png.split(b"IDAT", 1)[1])
                self.assertEqual(len(pixels), 2400 * (480 * 3 + 1))
                for ratio, percent in [(.22, None), (1., 100), (1.1892, 119)]:
                    rows = []
                    for dy in range(-248, 248, 8):
                        start = int(1200 + dy / ratio) * (480 * 3 + 1) + 1
                        color = int.from_bytes(pixels[start:start + 3], "big")
                        rows.append([0] * 12 + [color] * round(480 * ratio / 8))
                    self.assertTrue(run.band(rows, slot == 3, percent))
                    self.assertFalse(run.band(rows, slot != 3, percent))
                    self.assertFalse(run.band(rows, slot == 3, 119 if percent != 119 else 100))
            self.assertEqual(run.album_files(root), before)
            (root / paths[1]).write_bytes((root / paths[2]).read_bytes())
            self.assertNotEqual(run.album_files(root), before)

    def test_no_thumbnail_or_mixed_frames_as_proof(self):
        for pixels in [
            [], [[0xff00ff] * 7] * 6, [[0xff00ff] * 60] * 2,
            [[0xff00ff] * 60] * 22 + [[0x00ff00] * 60] * 15,
            [[0xff00ff, 0] * 60] * 22, [[0x888888] * 60] * 22,
        ]:
            self.assertFalse(run.band(pixels, False, 100))
            self.assertFalse(run.band(pixels, False, None))
        # A card of the other photo beside the photo neither hides nor proves it.
        photo, card = [0xff00ff] * 13 + [0] * 20, [0x00ff00] * 9
        rows = [photo + card] * 9 + [photo + [0] * 9] * 13
        self.assertTrue(run.band(rows, False, None))
        self.assertFalse(run.band(rows, True, None))

    def test_framebuffer_lifetime_and_private_keyboard_guard(self):
        display = Mock()
        display.active.return_value = False
        self.assertFalse(run.visible(display, False, 100))
        display.image.assert_not_called()
        display.active.return_value = True
        display.image.return_value = 123
        display.pixel.side_effect = RuntimeError("read failed")
        with self.assertRaisesRegex(RuntimeError, "read failed"):
            run.visible(display, False, 100)
        display.destroy.assert_called_once_with(123)

    def test_shutdown_keeps_nonzero_codes_signals_and_timeout_fatal_without_retry(self):
        for code, reason in [(1, "exit 1"), (101, "exit 101"), (-11, "signal 11")]:
            with self.subTest(code=code):
                probe = reader(cache())
                probe.player = Mock()
                probe.player.wait.return_value = code
                probe.key = Mock()
                with self.assertRaisesRegex(RuntimeError, reason):
                    probe.shutdown()
                probe.key.assert_called_once_with(run.ax.CTRL, "w")
                probe.player.wait.assert_called_once_with(timeout=8)
        probe.player.wait.side_effect = subprocess.TimeoutExpired("iris", 8)
        with self.assertRaises(subprocess.TimeoutExpired):
            probe.shutdown()

    def test_shutdown_diagnostics_reject_foreign_partial_or_unbounded_messages(self):
        marker = b"iris-next-dev: profile shutdown interrupted"
        for code, raw, expected in (
            (1, b"secret" * 900 + b"\n" + marker + b"\n", "(exit 1) phase=profile-interrupted"),
            (1, b"iris-next-dev: plugin shutdown failed\n", "(exit 1) phase=plugin-failed"),
            (1, b"iris-next-dev: temporary profile cleanup failed\n", "(exit 1) phase=session-cleanup"),
            (1, b"secret " + marker + b"\n", "(exit 1) phase=unknown"),
            (1, marker + b"\nsecret\n", "(exit 1) phase=unknown"),
            (1, marker, "(exit 1) phase=unknown"),
            (1, b"\xff\0secret\n", "(exit 1) phase=unknown"),
            (-6, marker + b"\n", "(signal 6)"),
            (101, marker + b"\n", "(exit 101)"),
        ):
            with (self.subTest(code=code, expected=expected), tempfile.TemporaryDirectory() as folder,
                  patch.object(run, "child", return_value=nullcontext(Mock())) as child):
                with self.assertRaises(RuntimeError) as raised:
                    with run.gallery_player(["iris"], Path(folder), {}, "linux-wayland"):
                        stream = child.call_args.kwargs["stderr"]
                        stream.write(raw)
                        raise run.ax.ShutdownFailure(code)
                self.assertEqual(str(raised.exception), "linux-wayland player failed during shutdown " + expected)
                self.assertTrue(stream.closed)
                child.assert_called_once()

    def test_missing_environment_stops_before_launch(self):
        for host in ("darwin", "linux"):
            with (
                patch.object(run.sys, "platform", host),
                patch.object(run.shutil, "which", return_value=None),
                patch.object(run, "desktop") as desktop,
                self.assertRaises(RuntimeError),
            ):
                run.run(Path("iris"), "linux-wayland")
            desktop.assert_not_called()


if __name__ == "__main__":
    unittest.main()
