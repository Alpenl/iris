"""Unit tests for tests/probes/webdav_viewer/replay.py (IR-158, IR-159)."""
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "tests/probes/webdav_viewer"))
import replay  # noqa: E402


class WebDavViewerReplayTests(unittest.TestCase):
    def _fixture(self, payload: bytes, *, plugin: str = "example.viewer") -> replay.Fixture:
        return replay.Fixture(
            plugin=plugin,
            sha256=sha256(payload).hexdigest(),
            install="install_viewer_fixture",
            desktop="signed_viewer_fixture_reads_and_turns_one_page",
        )

    def test_check_rejects_symlinks_and_digest_mismatch(self):
        with tempfile.TemporaryDirectory(prefix="iris-wv-check-") as td:
            root = Path(td).resolve()
            payload = b"PK\x03\x04viewer-archive"
            fixture = self._fixture(payload)
            real = root / "archive.irisplugin"
            real.write_bytes(payload)
            self.assertEqual(replay.check(real, fixture), payload)

            # Symlinked archive MUST be rejected by read_pinned (IR-158).
            # On non-admin Windows runners without Developer Mode, symlink_to raises
            # OSError(winerror=1314); fall back to mocking Path.is_symlink without skipping
            # so test_probe_drivers.py keeps exact OK (0 skipped) across all platforms.
            link = root / "link.irisplugin"
            try:
                link.symlink_to(real)
            except OSError as exc:
                if getattr(exc, "winerror", None) != 1314:
                    raise
                with patch.object(Path, "is_symlink", return_value=True):
                    with self.assertRaisesRegex(ValueError, "missing or changed archive"):
                        replay.check(real, fixture)
            else:
                with self.assertRaisesRegex(ValueError, "missing or changed archive"):
                    replay.check(link, fixture)

            # Also verify the Path.is_symlink fallback path directly on all platforms.
            with patch.object(Path, "is_symlink", return_value=True):
                with self.assertRaisesRegex(ValueError, "missing or changed archive"):
                    replay.check(real, fixture)

            # Digest mismatch MUST be rejected
            real.write_bytes(payload + b"!")
            with self.assertRaisesRegex(ValueError, "missing or changed archive"):
                replay.check(real, fixture)

    def test_exact_enforces_libtest_format_single_pass_and_redacts_failure_output(self):
        with tempfile.TemporaryDirectory(prefix="iris-wv-exact-") as td:
            root = Path(td).resolve()
            binary = root / "test-bin"
            binary.write_bytes(b"stub")
            captured_cmd: list[str] = []

            ok_out = (
                "running 1 test\n"
                "test demo::case ... ok\n\n"
                "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
            )

            def ok_run(cmd, **kwargs):
                captured_cmd.extend(cmd)
                return subprocess.CompletedProcess(cmd, 0, stdout=ok_out, stderr="")

            with patch.object(replay.subprocess, "run", side_effect=ok_run):
                replay.exact(binary, "demo::case", root, {}, label="example.viewer")
            self.assertIn("--format=pretty", captured_cmd)
            self.assertIn("--color=never", captured_cmd)

            # Reject zero-hit, ignored, stray preamble, and non-zero exit while REDACTING stdout/stderr (IR-158)
            secret = "SENSITIVE-PATH-AND-TOKEN-XYZ"
            bad_cases = [
                (0, "running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out; finished in 0.00s\n", secret),
                (0, "running 1 test\ntest demo::case ... ignored\n\ntest result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s\n", secret),
                (0, f"stray preamble {secret}\n" + ok_out, ""),
                (1, ok_out + secret, secret),
            ]
            for rc, stdout, stderr in bad_cases:
                with (
                    self.subTest(rc=rc, stdout=stdout[:25]),
                    patch.object(
                        replay.subprocess,
                        "run",
                        return_value=subprocess.CompletedProcess([], rc, stdout=stdout, stderr=stderr),
                    ),
                ):
                    with self.assertRaises(ValueError) as ctx:
                        replay.exact(binary, "demo::case", root, {}, label="example.viewer")
                    self.assertNotIn(secret, str(ctx.exception))
                    self.assertIn("example.viewer: expected one passing demo::case", str(ctx.exception))

    def test_exercise_strips_fixture_package_from_desktop_env_and_preserves_mpv_lib_dir(self):
        with tempfile.TemporaryDirectory(prefix="iris-wv-ex-") as td:
            root = Path(td).resolve()
            payload = b"PK\x03\x04viewer-archive"
            fixture = self._fixture(payload)
            archive = root / "example.viewer-v0.0.1.irisplugin"
            archive.write_bytes(payload)
            host = root / "host-test"
            desktop = root / "desktop-test"
            host.write_bytes(b"host")
            desktop.write_bytes(b"desktop")
            mpv_dir = root / "mpv-sdk"
            mpv_dir.mkdir()

            seen_envs: list[tuple[Path, str, dict]] = []

            def fake_exact(binary, name, cwd, env, *, label):
                seen_envs.append((binary, name, dict(env)))
                if binary == host:
                    rel = Path(env["IRIS_WASM_FIXTURE_DIR"]) / "release"
                    rel.mkdir(parents=True, exist_ok=True)
                    (rel / f"{fixture.plugin}-v0.0.1.irisplugin").write_bytes(payload)

            with (
                patch.dict(os.environ, {"MPV_LIB_DIR": str(mpv_dir)}, clear=False),
                patch.object(replay, "exact", side_effect=fake_exact),
            ):
                replay.exercise(fixture, archive, host, desktop)

            self.assertEqual(len(seen_envs), 2)
            host_env = seen_envs[0][2]
            desktop_env = seen_envs[1][2]
            # Host receives IRIS_VIEWER_FIXTURE_PACKAGE; desktop MUST NOT receive it (IR-159)
            self.assertEqual(host_env.get("IRIS_VIEWER_FIXTURE_PACKAGE"), str(archive))
            self.assertNotIn("IRIS_VIEWER_FIXTURE_PACKAGE", desktop_env)
            # MPV_LIB_DIR is preserved in both host and desktop environments (IR-159)
            self.assertEqual(host_env.get("MPV_LIB_DIR"), str(mpv_dir))
            self.assertEqual(desktop_env.get("MPV_LIB_DIR"), str(mpv_dir))

    def test_main_rejects_hardlinked_host_and_desktop_binaries_and_runs_inputs_only(self):
        with tempfile.TemporaryDirectory(prefix="iris-wv-main-") as td:
            root = Path(td).resolve()
            sdk_bytes = b"sdk-archive"
            leaf_bytes = b"leaf-archive"
            sdk_path = root / "sdk.irisplugin"
            leaf_path = root / "leaf.irisplugin"
            sdk_path.write_bytes(sdk_bytes)
            leaf_path.write_bytes(leaf_bytes)
            host = root / "host-bin"
            host.write_bytes(b"bin")
            hardlink = root / "desktop-hardlink"
            os.link(host, hardlink)

            sdk_fix = self._fixture(sdk_bytes, plugin="example.viewer")
            leaf_fix = self._fixture(leaf_bytes, plugin="studio.leaf")

            with (
                patch.object(replay, "SDK", sdk_fix),
                patch.object(replay, "LEAF", leaf_fix),
            ):
                # Hardlinked host and desktop binaries MUST be rejected via samefile() (IR-158)
                stderr = io.StringIO()
                with patch.object(sys, "stderr", stderr), self.assertRaises(SystemExit) as ctx:
                    replay.main([
                        "--sdk-package", str(sdk_path),
                        "--leaf-package", str(leaf_path),
                        "--host-test", str(host),
                        "--desktop-test", str(hardlink),
                    ])
                self.assertEqual(ctx.exception.code, 1)
                self.assertIn("two distinct test binaries", stderr.getvalue())

                # --inputs-only succeeds cleanly and emits JSON summary
                stdout = io.StringIO()
                with patch.object(sys, "stdout", stdout):
                    replay.main([
                        "--sdk-package", str(sdk_path),
                        "--leaf-package", str(leaf_path),
                        "--inputs-only",
                    ])
                summary = json.loads(stdout.getvalue())
                self.assertFalse(summary["runtime_executed"])
                self.assertEqual(summary["tests_passed"], 0)


if __name__ == "__main__":
    unittest.main()
