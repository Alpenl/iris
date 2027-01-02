"""Include all offline native probe drivers' tests in the ordinary gate."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import unittest


ROOT = Path(__file__).resolve().parents[1]
PROBES = ROOT / "tests" / "probes"

# Suites intentionally executed through a dedicated entry point instead of a
# direct `python -B <file>` run. Every other `tests/probes/**/test_*.py` file
# is discovered and run automatically so newly added probe suites cannot
# silently drift out of CI.
DELEGATED_SUITES = {
    "learning/test_windows.py": "imported and executed by tests/probes/learning/test_run.py",
    "legacy_profile/test_verify_import.py": "offline helpers executed by test_legacy_profile_verify_import_offline",
    "site/test_preview.py": "executed by required suite scripts/test_site_preview.py",
}

EXPECTED_DISCOVERED = {
    "audio_output/test_run.py",
    "capture/test_run.py",
    "community/test_signed_matrix.py",
    "feed/test_uia.py",
    "gallery_faults/test_run.py",
    "learning/test_run.py",
    "legacy_profile/test_run.py",
    "linux_baseline/test_run.py",
    "linux_gallery/test_run.py",
    "media_pressure/test_run.py",
    "model/test_run.py",
    "mpris/test_run.py",
    "platform/test_run.py",
    "visual_replay/test_run.py",
    "webdav_viewer/test_replay.py",
    "webview/test_run.py",
}


def discover_probe_suites(probes_root: Path = PROBES) -> list[str]:
    suites = sorted(
        path.relative_to(probes_root).as_posix()
        for path in probes_root.rglob("test_*.py")
        if path.is_file() and not path.is_symlink()
    )
    if not suites:
        raise RuntimeError(f"no probe test suites discovered under {probes_root}")
    return suites


class ProbeDrivers(unittest.TestCase):
    def test_every_probe_suite_is_discovered_or_explicitly_delegated(self):
        discovered = set(discover_probe_suites())
        self.assertTrue(
            set(DELEGATED_SUITES).issubset(discovered),
            f"stale delegated probe suite entries: {sorted(set(DELEGATED_SUITES) - discovered)}",
        )
        direct = discovered - set(DELEGATED_SUITES)
        self.assertTrue(
            EXPECTED_DISCOVERED.issubset(direct),
            f"missing expected probe test suites: {sorted(EXPECTED_DISCOVERED - direct)}",
        )
        site_wrapper = (ROOT / "scripts" / "test_site_preview.py").read_text(encoding="utf-8")
        self.assertIn("tests/probes/site", site_wrapper)
        self.assertIn("test_preview.py", site_wrapper)

    def test_driver_evidence(self):
        # Multiple drivers import a sibling named `run`. Launch each suite in
        # its own subprocess so none can silently test another driver's module.
        direct = [rel for rel in discover_probe_suites() if rel not in DELEGATED_SUITES]
        self.assertTrue(direct)
        for rel in direct:
            with self.subTest(probe=rel):
                cmd = [sys.executable, "-B", str(PROBES / rel)]
                if rel == "learning/test_run.py":
                    cmd.append("-v")
                run = subprocess.run(
                    cmd,
                    capture_output=True,
                    timeout=60,
                    text=True,
                    errors="replace",
                )
                report = run.stdout + run.stderr
                self.assertEqual(run.returncode, 0, report)
                self.assertRegex(report, r"(?m)^Ran [1-9][0-9]* tests? in ", report)
                last_line = report.strip().splitlines()[-1]
                if rel == "webview/test_run.py" and not shutil.which("node") and not os.environ.get("CI"):
                    # Without local Node.js, the 3 pure-Python CSP/fallback tests
                    # must still execute and pass while the 2 Node checks skip explicitly.
                    self.assertRegex(report, r"(?m)^Ran 5 tests in ", report)
                    self.assertEqual(last_line, "OK (skipped=2)", report)
                else:
                    self.assertEqual(last_line, "OK", report)
                if rel == "learning/test_run.py":
                    self.assertIn("ObservationTests", report)
                    self.assertIn("SessionTests", report)

    def test_macos_thumbnail_probe_offline(self):
        script = ROOT / "scripts" / "probes" / "macos_thumbnail" / "test_run.py"
        run = subprocess.run(
            [sys.executable, "-B", str(script)],
            capture_output=True,
            timeout=60,
            text=True,
            errors="replace",
        )
        report = run.stdout + run.stderr
        self.assertEqual(run.returncode, 0, report)
        self.assertRegex(report, r"(?m)^Ran [1-9][0-9]* tests? in ", report)
        self.assertEqual(report.strip().splitlines()[-1], "OK", report)

    def test_legacy_profile_verify_import_offline(self):
        folder = PROBES / "legacy_profile"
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
