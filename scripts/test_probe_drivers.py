"""Include the native probe drivers' offline tests in the ordinary gate."""
from pathlib import Path
import subprocess
import sys
import unittest


class ProbeDrivers(unittest.TestCase):
    def test_driver_evidence(self):
        # Two drivers import a sibling named run. Launch them separately so
        # neither can silently test the module imported by the first suite.
        probes = Path(__file__).resolve().parents[1] / "tests" / "probes"
        for name in ("capture", "learning", "legacy_profile", "mpris", "platform", "linux_gallery", "linux_baseline",
                     "gallery_faults", "visual_replay", "media_pressure"):
            with self.subTest(probe=name):
                run = subprocess.run(
                    [sys.executable, "-B", str(probes / name / "test_run.py")],
                    capture_output=True, timeout=60, text=True, errors="replace",
                )
                report = run.stdout + run.stderr
                self.assertEqual(run.returncode, 0, report)
                self.assertRegex(report, r"(?m)^Ran [1-9][0-9]* tests? in ")
                self.assertEqual(report.strip().splitlines()[-1], "OK", report)

    def test_legacy_profile_verify_import_offline(self):
        folder = Path(__file__).resolve().parents[1] / "tests" / "probes" / "legacy_profile"
        run = subprocess.run(
            [sys.executable, "-B", "-m", "unittest", "test_verify_import.VerifyImportHelpersTests"],
            cwd=folder, capture_output=True, timeout=60, text=True, errors="replace",
        )
        report = run.stdout + run.stderr
        self.assertEqual(run.returncode, 0, report)
        self.assertRegex(report, r"(?m)^Ran [1-9][0-9]* tests? in ")
        self.assertEqual(report.strip().splitlines()[-1], "OK", report)


if __name__ == "__main__":
    unittest.main()
