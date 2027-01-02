"""Negative controls and offline samples for the M0-6a development probe."""
from copy import deepcopy
import os
import shutil
import unittest
from unittest.mock import Mock, call, patch

if __package__:
    from . import probe_plugin_ui as probe
else:
    import probe_plugin_ui as probe


EXPECTED = {
    "layout": ["restore", "mark", "close"],
    "button": {"id": "mark", "role": "button", "label": "标记片段", "command": "bookmark.add"},
}


def transcript(events):
    return "".join("plugin-ui: " + event + "\n" for event in events)


def select_after_write(readers, _writers, _exceptions, timeout):
    return (readers if timeout else [], [], [])


REQUEST = ["layout", "tab", "activate probe.mark"]
REVOKED = ["revoked"]
REGRANTED = ["revoked", "regranted"]
REMOUNTED = ["revoked", "restored", "remounted"]
UNMOUNTED = ["restored"]
ACTIVATE = "activate probe.mark"


class PluginUiTests(unittest.TestCase):
    def test_scan_and_configuration_do_not_start_a_runtime(self):
        with patch.object(probe.subprocess, "run", side_effect=AssertionError("executed while indexing")):
            self.assertEqual(probe.configuration(), EXPECTED)
            self.assertEqual(probe.command_id(), "probe.mark")
            self.assertIsNone(probe.activate("probe.other", allowed=True))
            self.assertIsNone(probe.activate("probe.mark", allowed=False))

    def test_no_unnamed_control_or_forged_layout(self):
        for label in (None, "", " \n", "name\0", "x" * 257):
            with self.subTest(label=label), self.assertRaises(ValueError):
                case = deepcopy(EXPECTED)
                if label is None:
                    del case["button"]["label"]
                else:
                    case["button"]["label"] = label
                probe.validate_panel(case)
        for layout in (["mark", "close"], ["restore", "mark", "mark"], ["mark", "close", "extra"]):
            with self.subTest(layout=layout), self.assertRaises(ValueError):
                probe.validate_panel(dict(EXPECTED, layout=layout))
        for field, value in (("id", "restore"), ("command", "other"), ("role", "input")):
            with self.subTest(field=field), self.assertRaises(ValueError):
                case = deepcopy(EXPECTED)
                case["button"][field] = value
                probe.validate_panel(case)

    def test_sample_script_and_jsx_sources_stay_aligned_and_fail_closed_without_deno(self):
        command_js = (probe.SAMPLES / "command.js").read_text(encoding="utf-8")
        panel_jsx = (probe.SAMPLES / "panel.jsx").read_text(encoding="utf-8")
        self.assertIn("probe.mark", command_js)
        self.assertIn("bookmark.add", command_js)
        self.assertIn("bookmark.add", panel_jsx)
        self.assertIn("标记片段", panel_jsx)
        with patch.object(probe.shutil, "which", return_value=None):
            with self.assertRaisesRegex(RuntimeError, "Deno"):
                probe.sample(panel=False)
            with self.assertRaisesRegex(RuntimeError, "Deno"):
                probe.sample(panel=True)

    def test_explicit_activation_and_jsx_use_the_same_command(self):
        if not shutil.which("deno"):
            message = "the explicit script probe requires Deno"
            if (
                __name__ == "__main__"
                or os.environ.get("IRIS_REQUIRE_DENO") == "1"
                or os.environ.get("IRIS_REQUIRE_LOCAL_TOOLS") == "1"
            ):
                self.fail(message)
            self.skipTest(message)
        self.assertEqual(probe.activate("probe.mark", allowed=True), "bookmark.add")
        self.assertEqual(probe.jsx(), EXPECTED)
        with self.assertRaisesRegex(ValueError, "accessible name"):
            probe.jsx(omit_label=True)

    def test_missing_deno_fails_closed_under_strict_env(self):
        with (
            patch.object(shutil, "which", return_value=None),
            patch.dict(os.environ, {"IRIS_REQUIRE_DENO": "1"}, clear=False),
            self.assertRaises(AssertionError),
        ):
            self.test_explicit_activation_and_jsx_use_the_same_command()

    def test_script_runs_only_in_response_to_the_focused_button(self):
        expected = REQUEST + ["keyboard", ACTIVATE, "assistive", "denied", "restored",
                              "retired AX rejected", ACTIVATE, "retired", "closed"]
        probe.validate_native(0, transcript(expected), scripted=True)
        with self.assertRaises(RuntimeError):
            probe.validate_native(0, transcript(expected))
        for index, event in enumerate(expected):
            if event == ACTIVATE:
                with self.subTest(missing=index), self.assertRaises(RuntimeError):
                    probe.validate_native(0, transcript(expected[:index] + expected[index + 1:]), scripted=True)
        for bad in ([expected[2]] + expected[:2] + expected[3:],
                    expected[:3] + expected[2:], expected[:2] + ["activate other"] + expected[3:]):
            with self.subTest(bad=bad), self.assertRaises(RuntimeError):
                probe.validate_native(0, transcript(bad), scripted=True)
        with patch.object(probe, "sample", return_value=["another.command"]):
            with self.assertRaises(RuntimeError):
                probe.activate("probe.mark", allowed=True)
        with patch.object(probe, "sample", return_value=["bookmark.add", "bookmark.add"]):
            with self.assertRaises(RuntimeError):
                probe.activate("probe.mark", allowed=True)

    def test_invalid_button_requests_never_launch_js(self):
        child = Mock()
        child.poll.return_value = None
        for events in (["activate probe.mark"], ["layout", "tab", "activate other"],
                       ["tab", "layout", "activate probe.mark"],
                       ["layout", "tab", "activate probe.mark", "activate probe.mark"]):
            data = "".join(f"plugin-ui: {event}\n" for event in events).encode()
            with self.subTest(events=events), patch.object(probe.select, "select", side_effect=select_after_write), \
                    patch.object(probe.os, "read", side_effect=[data, b""]), patch.object(probe, "activate") as activate:
                with self.assertRaises(RuntimeError):
                    probe.request(child, "probe.mark")
                activate.assert_not_called()

    def test_failed_or_incomplete_request_never_launches_js(self):
        valid = transcript(REQUEST).encode()
        failure = b"plugin-ui failed: duplicate activation\n"
        for chunks, status in (([failure + valid], None), ([valid + failure], None),
                               ([valid + b"plugin-ui: activate pro"], None), ([valid], 0)):
            child = Mock()
            child.poll.return_value = status
            with self.subTest(chunks=chunks, status=status), \
                    patch.object(probe.select, "select", side_effect=select_after_write), \
                    patch.object(probe.os, "read", side_effect=chunks + [b""]), \
                    patch.object(probe, "activate", return_value="bookmark.add") as activate:
                with self.assertRaises(RuntimeError):
                    probe.request(child, "probe.mark")
                activate.assert_not_called()

    def test_already_queued_second_chunk_blocks_activation(self):
        child = Mock()
        child.poll.return_value = None
        chunks = [transcript(REQUEST).encode(), b"plugin-ui: activate probe.mark\n"]
        with patch.object(probe.select, "select", return_value=([1], [], [])), \
                patch.object(probe.os, "read", side_effect=chunks), patch.object(probe, "activate") as activate:
            with self.assertRaises(RuntimeError):
                probe.request(child, "probe.mark")
            activate.assert_not_called()

    def test_driver_holds_actual_reply_until_native_transition(self):
        for delay, gates in (("revoke", REVOKED), ("regrant", REGRANTED), ("remount", REMOUNTED),
                             ("unmount", UNMOUNTED)):
            child = Mock()
            child.poll.return_value = None
            request = transcript(REQUEST).encode()
            ready = transcript(gates).encode()

            def read_chunks():
                yield request[:12]
                yield request[12:]
                activate.assert_called_once_with("probe.mark", allowed=True)
                child.stdin.write.assert_called_once_with(b"!")
                child.stdin.flush.assert_called_once_with()
                yield ready

            with self.subTest(delay=delay), patch.object(probe.select, "select", side_effect=select_after_write), \
                    patch.object(probe.os, "read", side_effect=read_chunks()), \
                    patch.object(probe, "activate", return_value="bookmark.add") as activate:
                self.assertEqual(probe.request(child, "probe.mark", delay=delay), (request + ready, b"bookmark.add"))
                child.stdin.write.assert_called_once_with(b"!")

    def test_no_reply_release_when_regrant_or_remount_is_incomplete(self):
        for delay, gates in (("regrant", []), ("regrant", REVOKED), ("regrant", ["regranted"]),
                             ("regrant", REMOUNTED), ("regrant", ["revoked", "revoked", "regranted"]),
                             ("remount", []), ("remount", REVOKED), ("remount", ["remounted"]),
                             ("remount", ["revoked", "remounted"]), ("remount", ["revoked", "restored"]),
                             ("remount", REGRANTED), ("unmount", []), ("unmount", REVOKED),
                             ("unmount", ["restored", "remounted"])):
            child = Mock()
            child.poll.return_value = None
            chunks = [transcript(REQUEST).encode(), transcript(gates).encode(), b""]
            with self.subTest(delay=delay, gates=gates), patch.object(probe.select, "select", side_effect=select_after_write), \
                    patch.object(probe.os, "read", side_effect=chunks), \
                    patch.object(probe, "activate", return_value="bookmark.add"):
                with self.assertRaises(RuntimeError):
                    probe.request(child, "probe.mark", delay=delay)
                child.stdin.write.assert_called_once_with(b"!")

    def test_late_reply_evidence_requires_correct_rejection_and_live_button(self):
        for delay, gates, reason in (("revoke", REVOKED, "reply denied"), ("regrant", REGRANTED, "reply expired"),
                                     ("remount", REMOUNTED, "reply expired"), ("unmount", UNMOUNTED, "reply expired")):
            after = (["remounted"] if delay == "unmount" else []) + [ACTIVATE, "fresh", "closed"]
            expected = REQUEST + gates + [reason] + after
            probe.validate_native(0, transcript(expected), scripted=True, delay=delay)
            invalid = [expected[:i] + expected[i + 1:] for i in range(len(expected))]
            invalid += [expected[:i] + [step] + expected[i:] for i, step in enumerate(expected)]
            invalid += [REQUEST + gates + [wrong] + after
                        for wrong in ("keyboard", "reply denied", "reply expired") if wrong != reason]
            invalid.append(REQUEST + [reason] + gates + after)
            if delay == "unmount":
                invalid.append(REQUEST + ["restored", "remounted", reason, ACTIVATE, "fresh", "closed"])
            for events in invalid:
                with self.subTest(delay=delay, events=events), self.assertRaises(RuntimeError):
                    probe.validate_native(0, transcript(events), scripted=True, delay=delay)

    def test_no_local_fallback_after_keyboard_or_reopen(self):
        for delay, gates, next_requests in (
            (None, [], [["keyboard", ACTIVATE], ["assistive", "denied", "restored", "retired AX rejected", ACTIVATE]]),
            ("revoke", REVOKED, [["reply denied", ACTIVATE]]),
            ("regrant", REGRANTED, [["reply expired", ACTIVATE]]),
            ("remount", REMOUNTED, [["reply expired", ACTIVATE]]),
            ("unmount", UNMOUNTED, [["reply expired", "remounted", ACTIVATE]]),
        ):
            child = Mock()
            child.poll.return_value = None
            chunks = [transcript(REQUEST).encode()]
            if gates:
                chunks.append(transcript(gates).encode())
            chunks.extend(transcript(request).encode() for request in next_requests)
            with self.subTest(delay=delay), patch.object(probe.select, "select", side_effect=select_after_write), \
                    patch.object(probe.os, "read", side_effect=chunks), \
                    patch.object(probe, "activate", return_value="bookmark.add") as activate:
                self.assertEqual(probe.commands(child, "probe.mark", delay=delay),
                                 (b"".join(chunks), b"bookmark.add\n"))
                self.assertEqual(activate.call_args_list, [call("probe.mark", allowed=True)] * (1 + len(next_requests)))
                acknowledgments = [call(b"!")] if gates else []
                self.assertEqual(child.stdin.write.call_args_list,
                                 acknowledgments + [call(b"bookmark.add\n")] * len(next_requests))

    def test_unexpected_followup_does_not_run_js(self):
        for bad in (["keyboard"], ["keyboard", "denied", ACTIVATE],
                    ["keyboard", ACTIVATE, ACTIVATE], ["keyboard", "activate other"]):
            child = Mock()
            child.poll.return_value = None
            chunks = [transcript(REQUEST).encode(), transcript(bad).encode(), b""]
            with self.subTest(bad=bad), patch.object(probe.select, "select", side_effect=select_after_write), \
                    patch.object(probe.os, "read", side_effect=chunks), \
                    patch.object(probe, "activate", return_value="bookmark.add") as activate:
                with self.assertRaises(RuntimeError):
                    probe.commands(child, "probe.mark")
                activate.assert_called_once_with("probe.mark", allowed=True)

    def test_run_requires_configuration_live_and_all_late_cases(self):
        binary = probe.SAMPLES / "plugin.json"
        with patch.object(probe.sys, "platform", "darwin"), patch.object(probe, "native") as native, \
                patch.object(probe, "jsx", side_effect=[EXPECTED, ValueError("missing accessible name")]), \
                patch.object(probe, "sample", side_effect=AssertionError("premature JS")), patch("builtins.print"):
            probe.run(binary)
        self.assertEqual(native.call_args_list, [
            call(binary, EXPECTED), call(binary, EXPECTED, "probe.mark"),
            call(binary, EXPECTED, "probe.mark", delay="revoke"), call(binary, EXPECTED, "probe.mark", delay="regrant"),
            call(binary, EXPECTED, "probe.mark", delay="remount"),
            call(binary, EXPECTED, "probe.mark", delay="unmount"),
        ])

    def test_only_complete_native_evidence_counts(self):
        expected = ["layout", "tab", "keyboard", "assistive", "denied", "restored", "retired AX rejected", "retired", "closed"]

        def verify(tokens, status=0, diagnostics=""):
            probe.validate_native(status, "\n".join("plugin-ui: " + step for step in tokens), diagnostics)

        verify(expected)
        for i in range(len(expected)):
            with self.subTest(i=i), self.assertRaises(RuntimeError):
                verify(expected[:i] + expected[i + 1:])
            with self.subTest(i=i), self.assertRaises(RuntimeError):
                verify(expected[:i] + [expected[i]] + expected[i:])
        with self.assertRaises(RuntimeError):
            verify(expected, 1)
        with self.assertRaises(RuntimeError):
            verify(expected[::-1])
        with self.assertRaises(RuntimeError):
            verify(expected, diagnostics="plugin-ui failed: unexpected focus")


if __name__ == "__main__":
    unittest.main()
