"""Run the independent CLI starter checks in the repository's offline suite."""
if not __package__:
    from pathlib import Path
    import sys
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from tools.cli.tests.test_viewer_starter import ViewerStarter

__all__ = ("ViewerStarter",)

if __name__ == "__main__":
    import unittest
    unittest.main()
