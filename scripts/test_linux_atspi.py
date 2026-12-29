"""Offline AT-SPI failure cases. No desktop, D-Bus or reader is started here."""
import math
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest
from unittest.mock import Mock, patch

if __package__:
    from . import probe_linux_atspi as probe
    from . import probe_linux_session as session
else:
    import probe_linux_atspi as probe
    import probe_linux_session as session


OWNER = ":1.12"
ROOT = "/org/a11y/atspi/accessible/root"
BASE = "/org/a11y/atspi/accessible/0/"
# Independent wire values from the AT-SPI protocol, not the driver's constants.
ACTIVE = 1 << 1
FOCUS = 1 << 12
READY = (1 << 8) | (1 << 11) | (1 << 24) | (1 << 25) | (1 << 30)
MODAL = 1 << 16


def row(path, parent, role, name="", state=0, interfaces=(), hint=""):
    return [(OWNER, path), (OWNER, ROOT), (OWNER, parent), 0, 0,
            tuple("org.a11y.atspi." + i for i in ("Accessible", *interfaces)),
            name, role, hint, (state, 0)]


def modal_tree():
    return [
        row(ROOT, ROOT, 75),
        row(BASE + "1", ROOT, 23, "Iris", ACTIVE),
        row(BASE + "2", BASE + "1", 16, "命令面板", MODAL),
        row(BASE + "3", BASE + "2", 79, "搜索命令和设置", READY | FOCUS | 128, ("Component", "Text")),
        row(BASE + "4", BASE + "2", 43, "播放 / 暂停", READY, ("Component", "Action"), "Space"),
    ]


class NativeReadback(unittest.TestCase):
    def test_owner_matches_registered_application_pid_once(self):
        children = [(OWNER, ROOT), (":1.2", ROOT)]
        pid = {OWNER: 314, ":1.2": 159}.__getitem__
        self.assertEqual(probe.find_owner(children, pid, 314), OWNER)
        self.assertIsNone(probe.find_owner(children, pid, 999))
        for invalid in [children * 2, [(OWNER, BASE + "3")], [("player", ROOT)]]:
            with self.subTest(invalid=invalid), self.assertRaises(RuntimeError):
                probe.find_owner(invalid, lambda _: 314, 314)

    def test_cache_binds_one_active_frame_and_its_visible_focus(self):
        tree = probe.Tree(OWNER, modal_tree())
        self.assertEqual(tree.window, BASE + "1")
        self.assertEqual(tree.dialog, "命令面板")
        self.assertEqual(tree.focus, BASE + "3")
        self.assertEqual(tree.nodes[BASE + "4"].description, "Space")
        self.assertTrue(tree.nodes[BASE + "3"].usable())
        for index, field, value in [
            (2, 0, (":1.2", BASE + "2")), (2, 1, (":1.2", ROOT)),
            (3, 2, (":1.2", BASE + "2")), (3, 2, (OWNER, BASE + "4")),
            (4, 0, (OWNER, BASE + "3")), (4, 9, (READY | FOCUS, 0)),
            (4, 9, (READY | 64, 0)), (3, 9, (READY,)), (2, 9, (0, 0)),
        ]:
            rows = modal_tree()
            rows[index][field] = value
            if index == 3 and field == 2 and value == (OWNER, BASE + "4"):
                rows[4][2] = (OWNER, BASE + "3")
            with self.subTest(index=index, field=field), self.assertRaises(RuntimeError):
                probe.Tree(OWNER, rows)

    def test_modal_must_exclude_unfocused_background(self):
        for role, label in [(43, "播放"), (51, "音量"), (54, "1/2"), (79, "跳转时间")]:
            rows = modal_tree()
            rows.append(row(BASE + "5", BASE + "1", role, label, READY))
            with self.subTest(role=role), self.assertRaises(RuntimeError):
                probe.Tree(OWNER, rows)
        rows = modal_tree()
        rows.append(row(BASE + "5", ROOT, 23, "Iris", ACTIVE))
        with self.assertRaises(RuntimeError):
            probe.Tree(OWNER, rows)

    def test_missing_interface_or_disabled_is_unusable(self):
        for index, field, value in [
            (3, 5, ("org.a11y.atspi.Accessible", "org.a11y.atspi.Component")),
            (4, 5, ("org.a11y.atspi.Accessible", "org.a11y.atspi.Component")),
            (4, 9, (READY & ~(1 << 8), 0)),
            (4, 9, (READY & ~(1 << 11), 0)),
        ]:
            rows = modal_tree()
            rows[index][field] = value
            self.assertFalse(probe.Tree(OWNER, rows).nodes[rows[index][0][1]].usable())

    def driver(self):
        bus = Mock()
        player = Mock(pid=314)
        player.poll.return_value = None
        rows = modal_tree()
        replies = {
            "GetConnectionUnixProcessID": 314, "GetChildren": [(OWNER, ROOT)],
            "GetItems": rows, "GetName": "click", "DoAction": True,
        }
        bus.call.side_effect = lambda _owner, _path, _iface, method, *_: replies[method]
        return probe.Probe(player, Mock(), bus), replies

    def test_key_does_not_repair_or_follow_lost_focus(self):
        for fault in ("owner", "inactive", "replacement", "field", "exit"):
            with self.subTest(fault=fault):
                driver, replies = self.driver()
                driver.bus.get.return_value = "palette-search"
                driver.focused("palette-search", "搜索命令和设置", 79, dialog="命令面板")
                if fault == "owner":
                    replies["GetConnectionUnixProcessID"] = 159
                elif fault == "inactive":
                    replies["GetItems"][1][9] = (0, 0)
                elif fault == "replacement":
                    replies["GetItems"][1][0] = (OWNER, BASE + "8")
                    replies["GetItems"][2][2] = (OWNER, BASE + "8")
                elif fault == "field":
                    replies["GetItems"][3][9] = (READY | 128, 0)
                else:
                    driver.player.poll.return_value = 0
                with self.assertRaises(RuntimeError):
                    driver.key("Return")
                driver.display.press.assert_not_called()
                self.assertNotIn("GrabFocus", [request.args[3] for request in driver.bus.call.call_args_list])

    def test_call_rejection_is_not_retried_and_reused_path_cannot_be_retired(self):
        driver, replies = self.driver()
        driver.bus.get.return_value = "palette-toggle_pause"
        button = driver.control("palette-toggle_pause", "播放 / 暂停", dialog="命令面板", hint="Space")
        with self.assertRaises(RuntimeError):
            driver.retired(button)
        replies["DoAction"] = False
        with self.assertRaises(RuntimeError):
            driver.click(button)
        attempts = [request.args for request in driver.bus.call.call_args_list if request.args[3] == "DoAction"]
        self.assertEqual(attempts, [(OWNER, BASE + "4", "org.a11y.atspi.Action", "DoAction", "b", "(0,)")])

    def test_duplicate_native_id_fails_even_with_an_outdated_label(self):
        driver, replies = self.driver()
        driver.bus.get.return_value = "transport"
        replies["GetItems"][4][6] = "播放"
        replies["GetItems"].append(row(BASE + "5", BASE + "2", 43, "暂停", READY, ("Component", "Action")))
        with self.assertRaisesRegex(RuntimeError, "ambiguous native control"):
            driver.control("transport", "播放", dialog="命令面板")

    def test_focus_hint_and_text_must_be_read_back(self):
        driver, replies = self.driver()
        driver.bus.get.side_effect = lambda *args: {
            "CharacterCount": 1, "CaretOffset": 1,
            "AccessibleId": "palette-search" if args[1] == BASE + "3" else "palette-toggle_pause"
        }[args[-1]]
        replies.update(GetText="8", GetNSelections=1, GetSelection=(0, 1))
        field = driver.focused("palette-search", "搜索命令和设置", 79, dialog="命令面板")
        driver.text(field, "8", selected=True)
        replies["GetSelection"] = (0, 0)
        # Let exactly one read fit. Invalid reads must time out, never correct
        # the control or accept a successful action acknowledgement.
        for check in (
            lambda: driver.text(field, "8", selected=True),
            lambda: driver.text(field, "8", caret=0),
            lambda: driver.text(field, "7", selected=True),
            lambda: driver.focused("palette-toggle_pause", "播放 / 暂停", dialog="命令面板"),
            lambda: driver.control("palette-toggle_pause", "播放 / 暂停", dialog="命令面板", hint="F10"),
            lambda: driver.control("palette-search", "搜索命令和设置", 79, dialog="设置"),
        ):
            with patch.object(probe.time, "monotonic", side_effect=[1, 1, 11]), patch.object(probe.time, "sleep"):
                with self.assertRaisesRegex(RuntimeError, "timed out"):
                    check()

    def test_shutdown_checks_both_owner_and_registry(self):
        for registered, connected in ((True, False), (False, True), (False, False)):
            with self.subTest(registered=registered, connected=connected):
                driver, replies = self.driver()
                driver.player.wait.return_value = 0
                replies["NameHasOwner"] = connected
                if not registered:
                    replies["GetChildren"] = []
                driver.until = time.monotonic() + 1
                if registered or connected:
                    with patch.object(probe.time, "monotonic", side_effect=[1, 1, 11]), patch.object(probe.time, "sleep"):
                        with self.assertRaisesRegex(RuntimeError, "registry removal"):
                            driver.shutdown()
                else:
                    driver.shutdown()
                driver.display.press.assert_called_once_with("Control_L", "w")

    def test_shutdown_distinguishes_nonzero_exit_codes_and_signals(self):
        for code, expected in ((1, "exit 1"), (101, "exit 101"), (-11, "signal 11")):
            with self.subTest(code=code):
                driver, _ = self.driver()
                driver.player.wait.return_value = code
                with self.assertRaisesRegex(probe.ShutdownFailure, expected) as raised:
                    driver.shutdown()
                self.assertEqual(raised.exception.code, code)
                driver.display.press.assert_called_once_with("Control_L", "w")

    def test_live_range_rejects_old_values_bad_bounds_and_non_numbers(self):
        self.assertTrue(probe.matches_range((0., 1.51, 10.), 1.5, 10))
        for values in [(0., 1., 10.), (1., 1.5, 10.), (0., 1.5, 18.),
                       (0., math.nan, 10.), (0., math.inf, 10.), (0., 10.02, 10.)]:
            with self.subTest(values=values):
                self.assertFalse(probe.matches_range(values, 1.5 if values[1] != 10.02 else 10., 10))

    def test_stale_requires_an_explicit_unknown_object_error(self):
        call = Mock(side_effect=session.BusError("org.freedesktop.DBus.Error.UnknownObject"))
        probe.require_retired(call)
        call.assert_called_once_with()
        for error in ["UnknownMethod", "ServiceUnknown", "NoReply", "NameHasNoOwner", "UnknownInterface"]:
            with self.subTest(error=error), self.assertRaises(RuntimeError):
                probe.require_retired(Mock(side_effect=session.BusError("org.freedesktop.DBus.Error." + error)))
        for accepted in [True, False, None]:
            with self.assertRaises(RuntimeError):
                probe.require_retired(Mock(return_value=accepted))

    def test_plates_have_distinct_media_content(self):
        with tempfile.TemporaryDirectory() as folder:
            first, second = probe.inputs(Path(folder))
            header, frames = first.read_bytes().split(b"\n", 1)
            self.assertEqual(len(frames), 100 * (6 + 96 * 64 * 3 // 2))
            self.assertNotEqual(frames[:len(frames) // 2], frames[len(frames) // 2:])
            self.assertEqual(second.read_bytes(), header + b"\n" + frames[len(frames) // 2:] + frames[:len(frames) // 2])

    def test_desktop_pixels_reject_blank_mixed_or_opposite_plates(self):
        red, blue = 0xFE0000, 0x0000FE
        for color, pixel, other in [("red", red, blue), ("blue", blue, red)]:
            self.assertTrue(session.plate([pixel] * 12, color))
            for pixels in [[], [0] * 12, [other] * 12, [pixel, other] * 6, [pixel] + [0] * 11]:
                self.assertFalse(session.plate(pixels, color))

    def test_non_linux_never_touches_a_display(self):
        with patch.object(probe.sys, "platform", "darwin"), patch.object(session.subprocess, "Popen") as popen:
            with self.assertRaises(RuntimeError):
                probe.run(Path("iris"), "linux-x11")
            popen.assert_not_called()

    def test_missing_weston_and_disabled_bus_do_not_fall_back(self):
        with (
            patch.object(probe.sys, "platform", "linux"),
            patch.object(probe.shutil, "which", side_effect=lambda name: name != "weston"),
            patch.object(session.subprocess, "Popen") as popen,
        ):
            with self.assertRaisesRegex(RuntimeError, "weston"):
                probe.run(Path("iris"), "linux-wayland")
            popen.assert_not_called()
        with patch.object(probe, "Bus") as bus:
            bus.return_value.get.return_value = False
            with self.assertRaisesRegex(RuntimeError, "not enabled"):
                probe.accessibility_address("unix:path=/private/bus")
            bus.return_value.call.assert_not_called()
            bus.return_value.close.assert_called_once()

    def test_keyboard_edges_are_sent_once_to_the_current_private_surface(self):
        display = session.PrivateDisplay.__new__(session.PrivateDisplay)
        display.display = 9
        display.active = Mock(return_value=True)
        display.keysym = {b"Control_L": 37, b"Shift_L": 50, b"p": 33}.__getitem__
        display.keycode = lambda _, key: key
        display.edge = Mock(return_value=True)
        display.sync = Mock()
        display.press("Control_L", "Shift_L", "p")
        self.assertEqual([request.args for request in display.edge.call_args_list],
                         [(9, n, 1, 0) for n in (37, 50, 33)] + [(9, n, 0, 0) for n in (33, 50, 37)])
        display.sync.assert_called_once_with(9, 0)
        display.active.return_value = False
        with self.assertRaises(RuntimeError):
            display.press("p")
        self.assertEqual(display.edge.call_count, 6)

    def test_virtual_desktop_never_inherits_login_bus_or_display(self):
        inherited = dict(DISPLAY=":0", WAYLAND_DISPLAY="login", XAUTHORITY="login-cookie",
                         DBUS_SESSION_BUS_ADDRESS="login-bus", XDG_RUNTIME_DIR="login-runtime",
                         AT_SPI_BUS_ADDRESS="login-atspi", IRIS_SETTINGS="login-profile")
        for target in ("linux-x11", "linux-wayland"):
            with (
                self.subTest(target=target), tempfile.TemporaryDirectory() as folder,
                patch.dict(os.environ, inherited) as saved,
                patch.object(session, "child") as child,
                patch.object(session, "PrivateDisplay") as display,
                patch.object(session, "announcement", side_effect=["101", "unix:path=/private/bus"]),
                patch.object(session, "weston") as weston,
            ):
                child.return_value.__enter__.return_value.poll.return_value = None
                weston.return_value.__enter__.return_value = dict(
                    DISPLAY=":101", WAYLAND_DISPLAY="wayland-iris", XDG_RUNTIME_DIR=folder,
                    DBUS_SESSION_BUS_ADDRESS="unix:path=/private/bus")
                with session.desktop(Path(folder), target) as (_, env):
                    self.assertEqual(env["DBUS_SESSION_BUS_ADDRESS"], "unix:path=/private/bus")
                    self.assertEqual(env["XDG_RUNTIME_DIR"], folder)
                    self.assertEqual(env["HOME"], folder)
                    self.assertNotIn("AT_SPI_BUS_ADDRESS", env)
                    self.assertNotIn("IRIS_SETTINGS", env)
                    if target == "linux-wayland":
                        self.assertNotIn("DISPLAY", env)
                        self.assertNotIn("XAUTHORITY", env)
                        self.assertEqual(env["WAYLAND_DISPLAY"], "wayland-iris")
                    else:
                        self.assertNotIn("WAYLAND_DISPLAY", env)
                        self.assertEqual(env["DISPLAY"], ":101")
                        self.assertEqual(env["XAUTHORITY"], str(Path(folder) / ".Xauthority"))
                self.assertEqual({k: saved[k] for k in inherited}, inherited)
                display.return_value.close.assert_called_once()

    def test_refuse_remote_or_fallback_bus_addresses(self):
        with patch.object(session.c, "CDLL") as library:
            for address in ["", "autolaunch:", "tcp:host=example", "unix:path=/a;unix:path=/b"]:
                with self.assertRaises(RuntimeError):
                    session.Bus(address)
            library.assert_not_called()

    def test_unresponsive_child_is_reaped_and_fails(self):
        process = Mock()
        process.poll.return_value = None
        process.wait.side_effect = [subprocess.TimeoutExpired("test", 4), -9]
        with patch.object(session.subprocess, "Popen", return_value=process):
            with self.assertRaisesRegex(RuntimeError, "failed to stop"):
                with session.child(["test"], Path("."), {}):
                    pass
        process.terminate.assert_called_once()
        process.kill.assert_called_once()
        self.assertEqual(process.wait.call_count, 2)
        process.stdout.close.assert_called_once()


if __name__ == "__main__":
    unittest.main()
