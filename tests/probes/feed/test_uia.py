"""Offline counterexamples for the Windows feed trace. Never launches Iris."""
from pathlib import Path
import runpy
import subprocess
import unittest


probe = runpy.run_path(Path(__file__).with_name("uia.py"))
validate = probe["validate"]


def trace():
    coordinates = {
        "geometry before": " -115.50 91.50 -24.00 91.50 0.00 0.00",
        "geometry expanded": " -115.50 185.50 70.00 91.50 -18.00 52.00",
        "geometry inserted": " -115.50 185.50 70.00 91.50 -18.00 52.00",
    }
    return [f"27 {row}{coordinates.get(row, '')}" for row in probe["EXPECTED"]]


class FeedTraceTests(unittest.TestCase):
    def test_reordered_missing_duplicate_and_wrong_process_steps_fail(self):
        rows = trace()
        self.assertEqual(validate(27, "\n".join(rows))[1][1], 185.5)
        for index, row in enumerate(rows):
            for new in ([], [row, row], ["29" + row[2:]]):
                with self.subTest(index=index), self.assertRaises(RuntimeError):
                    validate(27, "\n".join(rows[:index] + new + rows[index+1:]))
        with self.assertRaises(RuntimeError):
            validate(27, "\n".join(reversed(rows)))

    def test_same_top_is_insufficient_when_the_next_row_is_covered(self):
        original = "\n".join(trace())
        for old, new in (
            ("185.50 70.00", "185.50 -24.00"),
            ("185.50 70.00", "185.50 110.00"),
            ("185.50 70.00", "91.50 -24.00"),
            ("-18.00 52.00", "33.00 52.00"),
            ("-18.00 52.00", "-18.00 0.00"),
            ("-18.00 52.00", "-18.00 NaN"),
            ("inserted -115.50 185.50 70.00", "inserted -97.00 185.50 88.50"),
            ("inserted -115.50 185.50 70.00", "inserted -115.50 201.00 85.50"),
            ("row 0 8 True", "row 0 1 True"),
            ("row 1 1 False", "row 1 1 True"),
            ("draft 8 [转帖]", "draft 8 [首帖]"),
            ("retired draft rejected", "retired draft accepted"),
            ("播放 unchanged", "暂停 unchanged"),
        ):
            self.assertIn(old, original)
            with self.subTest(new=new), self.assertRaises(RuntimeError):
                validate(27, original.replace(old, new, 1))

    def test_sort_keeps_the_keyboard_target_visible_before_down(self):
        script = probe["helper"]()
        path = script.split("    Move-Row 35 64\n", 1)[1].split("    Move-Row 36 1\n", 1)[0]
        self.assertEqual([step.strip() for step in path.splitlines() if step.strip()], [
            "Invoke-Feed 'sort'", "Read-Order 64 63", "Move-Row 40 63",
            "Invoke-Feed 'sort'", "Read-Order 63 64", "Move-Row 40 64",
        ])
        original = "\n".join(trace())
        for old, new in (("visible order 64 63", "visible order 63 64"),
                         ("row 0 63 False", "row 0 64 False")):
            self.assertIn(old, original)
            with self.assertRaises(RuntimeError):
                validate(27, original.replace(old, new, 1))

    def test_collapse_waits_for_the_button_before_the_image_is_checked(self):
        script = probe["helper"]()
        close = script.split("    Set-FeedExpanded $false\n", 1)[1].split("    Send-IrisKey 34", 1)[0]
        self.assertEqual(close.count("Find-IrisNode 'feed-0-wave-1'"), 1)
        order = ["Wait-Iris 'collapsed'", "Find-IrisNode 'feed-expand'", "Name -cne '展开'",
                 "ExpandCollapseState.ToString() -ceq 'Collapsed'", "$script:stage = 'collapsed-image'",
                 "if (Find-IrisNode 'feed-0-wave-1') { throw", "Read-Row 0 1 $true"]
        steps = [close.index(item) for item in order]
        self.assertEqual(steps, sorted(steps))
        self.assertNotIn(".Collapse()", close)

    def test_driver_remains_scoped_and_uses_the_menu_and_native_rectangles(self):
        script = probe["helper"]()
        self.assertLess(len(subprocess.list2cmdline([script])), 31_000)
        for part in ("GetForegroundWindow() == hwnd", "Assert-IrisOwner $script:focused",
                     "Get-ProfileResult $commands '合成信息流'", "GetCurrentPattern($choice)",
                     "$neighbor.Current.BoundingRectangle", "$image.Current.BoundingRectangle",
                     "Test-IrisRetired 'draft'", "$player.CloseMainWindow()"):
            self.assertIn(part, script)
        for forbidden in ("SendKeys", "SendInput", "SetForegroundWindow", "RootElement",
                          "Test-ProfileSettings", "Start-Process", "Invoke-Expression"):
            self.assertNotIn(forbidden, script)


if __name__ == "__main__":
    unittest.main()
