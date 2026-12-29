"""Validate the probe's acceptance criteria offline. These tests do not open a window."""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import probe_video
else:
    import probe_video


def sample(*rows):
    return "".join(f"iris-probe: {row}\n" for row in rows)


class VideoProbeTests(unittest.TestCase):
    def test_evidence_is_ordered_complete_and_checks_real_colors_and_teardown(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        rows = ["created", "red 253 46 0", "AXButton pressed", "paused once", "volume 37",
                "overlay 16 17 19", "native composition committed", "blue 2 0 255", "keyboard resumed once",
                "cancel restored focus", "reopened 253 46 0", "delayed release", "shutdown finished"]
        good = sample(*rows)
        probe_video.validate(0, good, "", root)
        for index, row in enumerate(rows):
            for mutated in [rows[:index] + rows[index + 1:], rows[:index] + [row] + rows[index:]]:
                with self.subTest(row=row), self.assertRaises(RuntimeError):
                    probe_video.validate(0, sample(*mutated), "", root)
        for before, after in [("red 253 46 0", "red 0 0 0"), ("red 253 46 0", "red 256 0 0"),
                              ("blue 2 0 255", "blue 250 0 0"), ("blue 2 0 255", "blue"),
                              ("overlay 16 17 19", "overlay 253 46 0"), ("overlay 16 17 19","overlay 0 0 0"),
                              ("reopened 253 46 0", "reopened 2 0 255"), ("volume 37", "volume 100"), ("paused once", "paused twice")]:
            with self.subTest(after=after), self.assertRaises(RuntimeError):
                probe_video.validate(0, good.replace(before, after), "", root)
        for code, diagnostics in [(101, ""), (0, "iris-probe failed: mismatch"), (0, "iris-next-dev: cleanup failed")]:
            with self.assertRaises(RuntimeError):
                probe_video.validate(code, good, diagnostics, root)
        (root / "iris-next-dev-abandoned").mkdir()
        with self.assertRaisesRegex(RuntimeError, "unreleased"):
            probe_video.validate(0, good, "", root)

    def test_no_cross_platform_credit(self):
        with patch.object(probe_video.sys, "platform", "linux"), self.assertRaisesRegex(RuntimeError, "macOS"):
            probe_video.run(Path("missing"))
