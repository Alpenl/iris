"""Validate settings evidence without launching a window."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

if __package__:
    from . import photo_animation
    from .probe_settings import validate
else:
    import photo_animation
    from probe_settings import validate


class SettingsProbe(unittest.TestCase):
    def test_keyboard_checks_must_precede_the_requested_capture(self):
        with tempfile.TemporaryDirectory() as directory:
            image = Path(directory) / "settings.png"
            checks = [
                b"iris-probe: settings selected and revealed second font result",
                b"iris-probe: settings regions switched and shortcut filter toggled",
                b"iris-snapshot: ok " + os.fsencode(image),
            ]

            def trial(rows, error=b"", status=0):
                validate(subprocess.CompletedProcess([], status, b"\n".join(rows), error), image)

            with self.assertRaises(RuntimeError):
                trial(checks)
            image.write_bytes(b"\x89PNG\r\n\x1a\n" + bytes(32))
            with self.assertRaises(RuntimeError):
                trial(checks)
            image.write_bytes(photo_animation._png(False))
            trial(checks)
            for rows in (checks[::-1], checks + checks, checks[1:], checks[:-1], checks[::2]):
                with self.assertRaises(RuntimeError):
                    trial(rows)
            for error in (b"iris-snapshot: err wrong focus", b"iris-next-dev: setup failed"):
                with self.assertRaises(RuntimeError):
                    trial(checks, error)
            with self.assertRaises(RuntimeError):
                trial(checks, status=1)


if __name__ == "__main__":
    unittest.main()
