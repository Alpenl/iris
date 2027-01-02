"""Validate settings evidence without launching a window."""
import contextlib
import io
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import photo_animation, probe_settings
    from .probe_settings import run, validate
else:
    import photo_animation
    import probe_settings
    from probe_settings import run, validate


def _valid_stdout(image):
    return b"\n".join([
        b"iris-probe: settings selected and revealed second font result",
        b"iris-probe: settings regions switched and shortcut filter toggled",
        b"iris-snapshot: ok " + os.fsencode(image),
    ])


def _initial_report(**overrides):
    report = dict(revision=0, library=0, progress=0, layout=False,
                  resume=True, seek_step=5, simultaneous=True)
    report.update(overrides)
    return report


class SettingsProbe(unittest.TestCase):
    def test_keyboard_checks_must_precede_the_requested_capture(self):
        with tempfile.TemporaryDirectory() as directory:
            image = Path(directory) / "settings.png"
            checks = _valid_stdout(image).splitlines()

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
            for error in (
                b"iris-snapshot: err wrong focus",
                b"iris-next-dev: setup failed",
                b"thread 'main' panicked at teardown\n",
                b"iris-probe failed: late\n",
            ):
                with self.subTest(stderr=error), self.assertRaises(RuntimeError):
                    trial(checks, error)
            for extra in (
                b"iris-probe failed: late",
                b"thread 'main' panicked at exit",
                b"iris-snapshot: err unexpected",
                b"iris-next-dev: unexpected",
            ):
                with self.subTest(stdout=extra), self.assertRaises(RuntimeError):
                    trial([*checks, extra])
            with self.assertRaises(RuntimeError):
                trial(checks, status=1)

    def test_run_requires_macos(self):
        with patch.object(probe_settings.sys, "platform", "linux"):
            with self.assertRaisesRegex(RuntimeError, "macOS"):
                run(Path("iris"))

    def test_run_verifies_on_disk_preferences_and_allows_layout_only_changes(self):
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "iris"
            binary.write_bytes(b"bin")
            seen = {}

            class FakeRestart:
                def __init__(self, bin_path, root, env):
                    self.path = root / "fixture"
                    (self.path / "iris-next").mkdir(parents=True)
                    seen["restart"] = (bin_path, root, env)
                    self.after = _initial_report(layout=True)

                def probe(self, action):
                    self.action = action
                    return _initial_report()

                def inspect(self):
                    return self.after

            def fake_run(cmd, *, cwd, env, stdin, capture_output, timeout):
                seen["cmd"] = cmd
                seen["env"] = env
                image = Path(env["IRIS_DEV_SNAPSHOT"])
                image.write_bytes(photo_animation._png(False))
                # Closing a real window may persist window-layout.json without touching preferences.
                (Path(cmd[2]) / "iris-next" / "window-layout.json").write_text("{}", encoding="utf-8")
                return subprocess.CompletedProcess(cmd, 0, _valid_stdout(image), b"")

            out = io.StringIO()
            with (patch.object(probe_settings.sys, "platform", "darwin"),
                  patch.object(probe_settings, "Restart", FakeRestart),
                  patch.object(probe_settings.subprocess, "run", side_effect=fake_run),
                  contextlib.redirect_stdout(out)):
                run(binary)
            self.assertEqual(seen["cmd"][0], binary.resolve())
            self.assertEqual(seen["cmd"][1], "--dev-profile")
            self.assertEqual(seen["env"]["IRIS_DEV_SNAPSHOT_PANEL"], "settings-navigation")
            self.assertIn("preferences unchanged", out.getvalue())

    def test_run_rejects_settings_or_keymap_writes_even_when_sqlite_revision_is_unchanged(self):
        for filename, payload in (
            ("settings.toml", 'mono_font = "Courier"\n'),
            ("keymap.json", '{"bindings":{}}\n'),
        ):
            with self.subTest(filename=filename), tempfile.TemporaryDirectory() as directory:
                binary = Path(directory) / "iris"
                binary.write_bytes(b"bin")

                class FakeRestart:
                    def __init__(self, _bin, root, _env):
                        self.path = root / "fixture"
                        (self.path / "iris-next").mkdir(parents=True)

                    def probe(self, _action):
                        return _initial_report(revision=0)

                    def inspect(self):
                        return _initial_report(revision=0)

                def fake_run(cmd, *, env, **_kwargs):
                    image = Path(env["IRIS_DEV_SNAPSHOT"])
                    image.write_bytes(photo_animation._png(False))
                    (Path(cmd[2]) / "iris-next" / filename).write_text(payload, encoding="utf-8")
                    return subprocess.CompletedProcess(cmd, 0, _valid_stdout(image), b"")

                with (patch.object(probe_settings.sys, "platform", "darwin"),
                      patch.object(probe_settings, "Restart", FakeRestart),
                      patch.object(probe_settings.subprocess, "run", side_effect=fake_run)):
                    with self.assertRaisesRegex(RuntimeError, "navigation changed preferences"):
                        run(binary)

    def test_run_rejects_profile_revision_or_preference_counter_drift(self):
        with tempfile.TemporaryDirectory() as directory:
            binary = Path(directory) / "iris"
            binary.write_bytes(b"bin")

            class FakeRestart:
                def __init__(self, _bin, root, _env):
                    self.path = root / "fixture"
                    (self.path / "iris-next").mkdir(parents=True)

                def probe(self, _action):
                    return _initial_report(revision=0)

                def inspect(self):
                    return _initial_report(revision=1)

            def fake_run(cmd, *, env, **_kwargs):
                image = Path(env["IRIS_DEV_SNAPSHOT"])
                image.write_bytes(photo_animation._png(False))
                return subprocess.CompletedProcess(cmd, 0, _valid_stdout(image), b"")

            with (patch.object(probe_settings.sys, "platform", "darwin"),
                  patch.object(probe_settings, "Restart", FakeRestart),
                  patch.object(probe_settings.subprocess, "run", side_effect=fake_run)):
                with self.assertRaisesRegex(RuntimeError, "navigation changed profile state"):
                    run(binary)


if __name__ == "__main__":
    unittest.main()
