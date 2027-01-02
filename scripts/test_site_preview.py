"""Run the isolated bilingual site preview checks in the project suite."""
from pathlib import Path
import unittest


def load_tests(loader, _tests, _pattern):
    root = Path(__file__).resolve().parents[1]
    return loader.discover(str(root / "tests/probes/site"), pattern="test_preview.py")


if __name__ == "__main__":
    result = unittest.main(exit=False).result
    raise SystemExit(0 if result.testsRun and result.wasSuccessful() and not result.skipped else 1)
