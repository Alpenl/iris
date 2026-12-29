"""Negative controls and offline samples for the M0-6a development probe."""
from copy import deepcopy
import shutil
import unittest
from unittest.mock import Mock, patch

if __package__:
    from . import probe_plugin_ui as probe
else:
    import probe_plugin_ui as probe


EXPECTED = {
    "layout": ["restore", "mark", "close"],
    "button": {"id": "mark", "role": "button", "label": "标记片段", "command": "bookmark.add"},
}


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

    @unittest.skipUnless(shutil.which("deno"), "the explicit script probe requires Deno")
    def test_explicit_activation_and_jsx_use_the_same_command(self):
        self.assertEqual(probe.activate("probe.mark", allowed=True), "bookmark.add")
        self.assertEqual(probe.jsx(), EXPECTED)
        with self.assertRaisesRegex(ValueError, "accessible name"):
            probe.jsx(omit_label=True)

    def test_script_runs_only_in_response_to_the_focused_button(self):
        expected = ["layout", "tab", "activate probe.mark", "keyboard", "assistive",
                    "denied", "restored", "retired", "closed"]
        def transcript(events):
            return "".join("plugin-ui: " + e + "\n" for e in events)
        probe.validate_native(0, transcript(expected), scripted=True)
        with self.assertRaises(RuntimeError):
            probe.validate_native(0, transcript(expected))
        for bad in (expected[:2] + expected[3:], [expected[2]] + expected[:2] + expected[3:],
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
        for events in (["activate probe.mark"], ["layout", "tab", "activate other"],
                       ["tab", "layout", "activate probe.mark"],
                       ["layout", "tab", "activate probe.mark", "activate probe.mark"]):
            data = "".join(f"plugin-ui: {event}\n" for event in events).encode()
            with self.subTest(events=events), patch.object(probe.select, "select", return_value=([1], [], [])), \
                    patch.object(probe.os, "read", side_effect=[data, b""]), patch.object(probe, "activate") as activate:
                with self.assertRaises(RuntimeError):
                    probe.request(child, "probe.mark")
                activate.assert_not_called()

    def test_only_complete_native_evidence_counts(self):
        expected = ["layout", "tab", "keyboard", "assistive", "denied", "restored", "retired", "closed"]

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
