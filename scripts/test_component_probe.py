"""M0-6e / V06. Synthetic subprocess exercise, never a production sandbox or PPTX sign-off."""
import os
from pathlib import Path
import select
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[1]
FIXTURE = "tests/probes/component/worker.rs"
SANDBOX = Path("/usr/bin/sandbox-exec")
RGB = bytes.fromhex("ff0000 00ff00 0000ff ffffff")
GRAYMAP = b"P5\n2 2\n255\n" + bytes((76, 149, 28, 255))


def command(worker):
    if sys.platform != "darwin" or not SANDBOX.is_file():
        raise PermissionError("no tested isolation backend")
    # Test-only. The deprecated launcher uses the OS loader rules. Rust also needs
    # sysctl reads for its main-thread stack guard. Neither defines a shipping policy.
    profile = ('(version 1)(deny default)(import "dyld-support.sb")(allow sysctl-read)'
               '(allow process-exec file-read* file-map-executable (literal (param "WORKER")))')
    return [SANDBOX, "-D", f"WORKER={worker}", "-p", profile, worker]


def read_pipe(pipe, limit, timeout=3, phase="pipe read"):
    """Read at most limit bytes, even if the worker writes forever or never closes stdout."""
    deadline = time.monotonic() + timeout
    data = bytearray()
    while len(data) < limit:
        if not select.select([pipe], [], [], max(0, deadline - time.monotonic()))[0]:
            raise TimeoutError(f"{phase} overdue")
        part = os.read(pipe.fileno(), limit - len(data))
        if not part:
            break
        data.extend(part)
    return bytes(data)


def convert(worker, mode, pixels=RGB):
    if len(pixels) != 12:
        raise ValueError("invalid input size")
    control = mode == "control"
    argv = [worker] if control else command(worker)
    home = worker.parent
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        args = [*argv, "wait" if mode in ("cancel", "timeout") else mode, str(listener.getsockname()[1])]
        with subprocess.Popen(args, cwd=home, env={"HOME": str(home), "TMPDIR": str(home)}, close_fds=True,
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as child:
            try:
                permissions = read_pipe(child.stdout, 3)
                if control:
                    if child.wait(timeout=3):
                        raise RuntimeError("failed control process")
                    return permissions
                if not permissions:
                    raise RuntimeError("sandbox or native worker failed to start")
                if permissions != b"DDD":
                    raise PermissionError("expected OS denial of adjacent read, write and loopback connection")
                child.stdin.write(pixels)
                child.stdin.close()
                if mode in ("cancel", "timeout"):
                    if read_pipe(child.stdout, 1) != b"W":
                        raise RuntimeError("worker did not acknowledge the input")
                    if mode == "cancel":
                        child.terminate()
                        return child.wait(timeout=3)
                    read_pipe(child.stdout, 1, timeout=0.05, phase="conversion")
                    raise RuntimeError("expected a deadline overrun")
                output = read_pipe(child.stdout, len(GRAYMAP) + 1)
                if len(output) > len(GRAYMAP):
                    raise ValueError("excess output")
                if child.wait(timeout=3):
                    raise ChildProcessError(f"worker exit {child.returncode}")
                if len(output) != len(GRAYMAP):
                    raise ValueError("short output")
                return output
            finally:
                if child.poll() is None:
                    child.kill()
                child.wait(timeout=3)


class AdmissionTests(unittest.TestCase):
    def test_no_backend_or_wrong_size_refused_before_start(self):
        with patch.object(subprocess, "Popen") as start, patch.object(sys, "platform", "unknown"):
            with self.assertRaisesRegex(PermissionError, "no tested isolation"):
                convert(Path("unused"), "convert")
            with patch.object(sys, "platform", "darwin"), patch.object(Path, "is_file", return_value=False):
                with self.assertRaisesRegex(PermissionError, "no tested isolation"):
                    convert(Path("unused"), "convert")
            for pixels in (b"", RGB + b"x"):
                with self.assertRaisesRegex(ValueError, "input size"):
                    convert(Path("unused"), "convert", pixels)
            start.assert_not_called()


class NativeTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if sys.platform != "darwin" or not SANDBOX.is_file():
            raise unittest.SkipTest("M0-6e native isolation not available here")
        home = Path(cls.enterClassContext(tempfile.TemporaryDirectory())).resolve()
        (home / "neighbor").write_bytes(b"unrelated")
        cls.worker = home / "tile"
        subprocess.run(["rustc", "--edition=2024", "-Dwarnings", "-Copt-level=s", "-Cstrip=symbols",
                        FIXTURE, "-o", cls.worker], cwd=ROOT, check=True, timeout=60,
                       env=dict(os.environ, RUSTUP_AUTO_INSTALL="0"))

    def test_requires_actual_denials_before_receiving_input(self):
        self.assertEqual(convert(self.worker, "control"), b"AAA")
        with patch(f"{__name__}.command", return_value=[self.worker]):
            with self.assertRaisesRegex(PermissionError, "OS denial"):
                convert(self.worker, "convert")
        self.assertEqual(convert(self.worker, "convert"), GRAYMAP)

    def test_cleanup_after_abort_timeout_and_output_faults(self):
        local_popen = subprocess.Popen
        children = []

        def observe(*args, **kwargs):
            child = local_popen(*args, **kwargs)
            children.append(child)
            return child

        with patch.object(subprocess, "Popen", side_effect=observe):
            self.assertEqual(convert(self.worker, "cancel"), -signal.SIGTERM)
            with self.assertRaisesRegex(TimeoutError, "conversion overdue"):
                convert(self.worker, "timeout")
            self.assertEqual(children[-1].returncode, -signal.SIGKILL)
            with self.assertRaisesRegex(ChildProcessError, "exit 17"):
                convert(self.worker, "partial")
            for mode, error in (("overrun", "excess output"), ("short", "short output")):
                with self.assertRaisesRegex(ValueError, error):
                    convert(self.worker, mode)
            self.assertEqual(convert(self.worker, "convert"), GRAYMAP)
        self.assertEqual(len(children), 6)
        for child in children:
            self.assertTrue(child.stdin.closed and child.stdout.closed)
            self.assertIsNotNone(child.returncode)
            with self.assertRaises(ChildProcessError):
                os.waitpid(child.pid, os.WNOHANG)
        self.assertEqual((self.worker.parent / "neighbor").read_bytes(), b"unrelated")


if __name__ == "__main__":
    # The direct probe must not return success for an unsupported platform.
    if sys.platform != "darwin" or not SANDBOX.is_file():
        sys.exit("M0-6e blocked: no tested native isolation backend")
    unittest.main()
