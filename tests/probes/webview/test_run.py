"""Headless checks only. Application focus, WebGL and assistive technology require real hardware."""
import base64
from hashlib import sha256
import json
import os
from pathlib import Path
import shutil
import subprocess
import unittest
from unittest.mock import patch

import run


class WebViewTest(unittest.TestCase):
    def _require_node(self):
        if shutil.which("node"):
            return
        if os.environ.get("CI"):
            self.fail("node is required in CI for offline WebView script and GLB checks")
        self.skipTest("node is not installed locally")

    def test_page_only_allows_its_own_script_and_embedded_model(self):
        html = run.page()
        self.assertEqual(html.count(b"<script>"), 1)
        code = html.split(b"<script>")[1].split(b"</script>")[0]
        self.assertIn(b"script-src 'sha256-" + base64.b64encode(sha256(code).digest()) + b"'", html)
        self.assertIn(base64.b64encode(run.glb()), code)
        self.assertIn(b"default-src 'none'", html)
        for forbidden in b"file:", b"http:", b"https:", b"unsafe-inline", b"unsafe-eval":
            self.assertNotIn(forbidden, html)

    def test_page_script_syntax_under_node(self):
        self._require_node()
        html = run.page()
        code = html.split(b"<script>")[1].split(b"</script>")[0]
        subprocess.run(["node", "--check", "-"], input=code, check=True, timeout=10)

    def test_actual_glb_decoder_under_node_without_dom(self):
        self._require_node()
        report = run.probe("offline")
        self.assertEqual((report["vertices"], report["rejected"]), (12, 23))
        self.assertFalse(report["acceptance"])
        self.assertEqual(report["state"], "decoder_only")

    def test_missing_and_unsupported_platforms_do_not_create_any_process_or_read_a_page(self):
        with patch.object(run.subprocess, "run", side_effect=AssertionError), \
             patch.object(run, "page", side_effect=AssertionError), \
             patch.object(run, "compile_mac", side_effect=AssertionError):
            self.assertEqual(run.probe("missing")["reason"], "simulated_missing_backend")
            with patch.object(run.sys, "platform", "unsupported"):
                report = run.probe("native")
                self.assertEqual(report["state"], "disabled")
                self.assertFalse(report["player_enabled"] or report["acceptance"])

    def test_failed_or_incomplete_receipts_cannot_report_native_success(self):
        observed = dict(webgl_pixel_changes=4, synthetic_keyboard_returns=4, blocked_links=4,
                        late_messages_denied=["navigate", "revoke", "graphics", "close"],
                        focus_returns=["escape","tab","backtab","escape"],
                        fallback_recovered=["simulated_missing","webgl_context_lost"])
        for raw, code in [(b"", 0), (b"manual-closed", 0), (b"failure pixels", 1),
                          (json.dumps(observed).encode(), 1),
                          (json.dumps({**observed, "blocked_links": 2}).encode(), 0),
                          (json.dumps({**observed, "focus_returns": ["escape"] * 4}).encode(), 0),
                          (json.dumps({**observed, "fallback_recovered": ["simulated_missing"]}).encode(), 0),
                          (json.dumps({**observed, "late_messages_denied": ["navigate", "close"]}).encode(), 0)]:
            with self.subTest(raw=raw, code=code), \
                 patch.object(run.subprocess, "run", return_value=subprocess.CompletedProcess([], code, raw)), \
                 self.assertRaises(RuntimeError):
                run.launch("fixture", Path("."), False)


if __name__ == "__main__":
    unittest.main()
