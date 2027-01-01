"""M0-6e / V06. Synthetic subprocess exercise, never a production sandbox or PPTX sign-off."""
from contextlib import ExitStack, contextmanager
import ctypes
import errno
import os
from pathlib import Path
import platform
import select
import signal
import socket
import struct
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
HEADER = b"P5\n2 2\n255\n"
GRAYMAP = HEADER + bytes((76, 149, 28, 255))

if os.name == "nt":
    if __package__:
        from . import probe_component_windows as windows
    else:
        import probe_component_windows as windows


SYS_LANDLOCK_CREATE_RULESET = 444
SYS_LANDLOCK_ADD_RULE = 445
SYS_LANDLOCK_RESTRICT_SELF = 446
LANDLOCK_CREATE_RULESET_VERSION = 1 << 0
LANDLOCK_RULE_PATH_BENEATH = 1
LANDLOCK_ACCESS_FS_EXECUTE = 1 << 0
LANDLOCK_ACCESS_FS_READ_FILE = 1 << 2
LANDLOCK_ACCESS_FS_V1_ALL = 0x1FFF
PR_SET_NO_NEW_PRIVS = 38
SECCOMP_SET_MODE_FILTER = 1

LINUX_ARCH = {
    "x86_64": (
        0xC000003E,  # AUDIT_ARCH_X86_64
        317,         # SYS_seccomp
        # socket, connect, bind, listen, accept, accept4, sendto, recvfrom,
        # sendmsg, recvmsg, socketpair, fork, vfork, clone, clone3, ptrace
        (41, 42, 49, 50, 43, 288, 44, 45, 46, 47, 53, 57, 58, 56, 435, 101),
    ),
    "aarch64": (
        0xC00000B7,  # AUDIT_ARCH_AARCH64
        277,         # SYS_seccomp
        # socket, connect, bind, listen, accept, accept4, sendto, recvfrom,
        # sendmsg, recvmsg, socketpair, clone, clone3, ptrace
        (198, 203, 200, 201, 202, 242, 206, 207, 211, 212, 199, 220, 435, 117),
    ),
}


def linux_bpf_program(machine):
    """Build a seccomp-bpf program denying network, ptrace, and fork/clone with EACCES."""
    if machine not in LINUX_ARCH:
        raise PermissionError(f"unsupported Linux seccomp arch: {machine}")
    audit_arch, _, denied = LINUX_ARCH[machine]
    bpf_ld_w_abs = 0x20
    bpf_jmp_jeq_k = 0x15
    bpf_ret_k = 0x06
    ret_kill = 0x80000000
    ret_errno_eacces = 0x00050000 | errno.EACCES
    ret_allow = 0x7FFF0000
    insns = [
        struct.pack("HBBI", bpf_ld_w_abs, 0, 0, 4),        # load seccomp_data.arch
        struct.pack("HBBI", bpf_jmp_jeq_k, 1, 0, audit_arch),
        struct.pack("HBBI", bpf_ret_k, 0, 0, ret_kill),
        struct.pack("HBBI", bpf_ld_w_abs, 0, 0, 0),        # load seccomp_data.nr
    ]
    total = len(denied)
    for idx, nr in enumerate(denied):
        insns.append(struct.pack("HBBI", bpf_jmp_jeq_k, total - idx, 0, nr))
    insns.append(struct.pack("HBBI", bpf_ret_k, 0, 0, ret_allow))
    insns.append(struct.pack("HBBI", bpf_ret_k, 0, 0, ret_errno_eacces))
    return b"".join(insns), len(insns)


def linux_landlock_abi():
    if not sys.platform.startswith("linux"):
        return 0
    libc = ctypes.CDLL(None, use_errno=True)
    libc.syscall.restype = ctypes.c_long
    abi = libc.syscall(
        ctypes.c_long(SYS_LANDLOCK_CREATE_RULESET),
        ctypes.c_void_p(0),
        ctypes.c_size_t(0),
        ctypes.c_uint32(LANDLOCK_CREATE_RULESET_VERSION),
    )
    return int(abi) if abi >= 1 else 0


def linux_supported():
    return platform.machine() in LINUX_ARCH and linux_landlock_abi() >= 1


def process_limits():
    """Cap the tested POSIX child before exec, without changing the parent."""
    import resource

    bounds = [
        (resource.RLIMIT_CPU, 6), (resource.RLIMIT_FSIZE, 0),
        (resource.RLIMIT_CORE, 0), (resource.RLIMIT_NOFILE, 64),
    ]
    # Darwin's address space includes the shared cache. RLIMIT_AS is not a
    # portable resident memory bound. This fixture has its own byte budgets.
    if sys.platform.startswith("linux"):
        bounds.append((resource.RLIMIT_AS, 64 << 20))
    for res, value in bounds:
        soft, hard = resource.getrlimit(res)
        limit = min(soft, value) if soft != resource.RLIM_INFINITY else value
        ceiling = min(hard, value) if hard != resource.RLIM_INFINITY else value
        resource.setrlimit(res, (limit, ceiling))
        actual = resource.getrlimit(res)
        if any(n == resource.RLIM_INFINITY or n > value for n in actual):
            raise PermissionError("child resource limits unavailable")


def linux_preexec(worker):
    """Apply Landlock (allow only worker + system loader RO/EX), seccomp-bpf, and rlimits."""
    machine = platform.machine()
    _, sys_seccomp, _ = LINUX_ARCH[machine]
    bpf_bytes, bpf_len = linux_bpf_program(machine)
    abi = linux_landlock_abi()
    if abi < 1:
        raise PermissionError("Linux Landlock LSM unavailable")
    allow_paths = [str(worker)]
    for sys_dir in ("/lib", "/lib64", "/usr/lib", "/usr/lib64", "/etc/ld.so.cache"):
        if os.path.exists(sys_dir):
            allow_paths.append(sys_dir)

    def _seal():
        process_limits()
        libc = ctypes.CDLL(None, use_errno=True)
        libc.syscall.restype = ctypes.c_long
        libc.prctl.restype = ctypes.c_int
        if libc.prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0:
            raise PermissionError("PR_SET_NO_NEW_PRIVS failed")

        handled = LANDLOCK_ACCESS_FS_V1_ALL
        if abi >= 2:
            handled |= 1 << 13  # LANDLOCK_ACCESS_FS_REFER
        if abi >= 3:
            handled |= 1 << 14  # LANDLOCK_ACCESS_FS_TRUNCATE
        attr = ctypes.create_string_buffer(struct.pack("<Q", handled))
        ruleset_fd = libc.syscall(
            ctypes.c_long(SYS_LANDLOCK_CREATE_RULESET),
            ctypes.byref(attr),
            ctypes.c_size_t(8),
            ctypes.c_uint32(0),
        )
        if ruleset_fd < 0:
            raise PermissionError("landlock_create_ruleset failed")
        try:
            o_path = getattr(os, "O_PATH", 0o10000000)
            allowed_access = LANDLOCK_ACCESS_FS_EXECUTE | LANDLOCK_ACCESS_FS_READ_FILE
            for path in allow_paths:
                fd = os.open(path, o_path | os.O_CLOEXEC)
                try:
                    # struct landlock_path_beneath_attr { __u64 allowed_access; __s32 parent_fd; } (packed)
                    rule = ctypes.create_string_buffer(struct.pack("<Qi", allowed_access, fd))
                    rc = libc.syscall(
                        ctypes.c_long(SYS_LANDLOCK_ADD_RULE),
                        ctypes.c_int(ruleset_fd),
                        ctypes.c_uint32(LANDLOCK_RULE_PATH_BENEATH),
                        ctypes.byref(rule),
                        ctypes.c_uint32(0),
                    )
                    if rc != 0:
                        raise PermissionError(f"landlock_add_rule failed for {path}")
                finally:
                    os.close(fd)
            if libc.syscall(ctypes.c_long(SYS_LANDLOCK_RESTRICT_SELF), ctypes.c_int(ruleset_fd), ctypes.c_uint32(0)) != 0:
                raise PermissionError("landlock_restrict_self failed")
        finally:
            os.close(ruleset_fd)

        buf = ctypes.create_string_buffer(bpf_bytes, len(bpf_bytes))

        class SockFprog(ctypes.Structure):
            _fields_ = [("len", ctypes.c_ushort), ("filter", ctypes.c_void_p)]

        prog = SockFprog(bpf_len, ctypes.addressof(buf))
        if libc.syscall(ctypes.c_long(sys_seccomp), ctypes.c_uint32(SECCOMP_SET_MODE_FILTER), ctypes.c_uint32(0), ctypes.byref(prog)) != 0:
            raise PermissionError("seccomp filter install failed")

    return _seal


def supported():
    return (
        sys.platform == "win32"
        or (sys.platform == "darwin" and SANDBOX.is_file())
        or (sys.platform.startswith("linux") and linux_supported())
    )


def command(worker):
    if sys.platform != "darwin" or not SANDBOX.is_file():
        raise PermissionError("no tested isolation backend")
    # Test-only. The deprecated launcher uses the OS loader rules. Rust also needs
    # sysctl reads for its main-thread stack guard. Neither defines a shipping policy.
    profile = ('(version 1)(deny default)(import "dyld-support.sb")(allow sysctl-read)'
               '(allow process-exec file-read* file-map-executable (literal (param "WORKER")))')
    return [SANDBOX, "-D", f"WORKER={worker}", "-p", profile, worker]


def read_pipe(pipe, limit, timeout=3, phase="pipe read", *, check=None):
    """Read at most limit bytes, even if the worker writes forever or never closes stdout."""
    deadline = time.monotonic() + timeout
    data = bytearray()
    while len(data) < limit:
        if check is not None:
            check()
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError(f"{phase} overdue")
        size = limit - len(data)
        if sys.platform == "win32":
            # Windows select() only accepts sockets. Never block waiting for a full frame.
            available = windows.available(pipe)
            if available is None:
                break
            if not available:
                time.sleep(min(0.005, remaining))
                continue
            size = min(size, available)
        elif not select.select([pipe], [], [], min(remaining, 0.02) if check else remaining)[0]:
            continue
        part = os.read(pipe.fileno(), size)
        if not part:
            break
        data.extend(part)
    return bytes(data)


def start_worker(worker, args, *, control, sid=None):
    home = str(worker.parent)
    env = {"HOME": home, "TMPDIR": home}
    if sys.platform == "win32":
        env.update(SystemRoot=os.environ.get("SystemRoot", ""), USERPROFILE=home, TEMP=home, TMP=home,
                   LOCALAPPDATA=home, APPDATA=home)
        if not control:
            return windows.process(worker, args, env, sid)
    if sys.platform.startswith("linux"):
        preexec = None if control else linux_preexec(worker)
        return subprocess.Popen([worker, *args], cwd=home, env=env, close_fds=True,
                                preexec_fn=preexec, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.DEVNULL)
    argv = [worker] if control else command(worker)
    return subprocess.Popen([*argv, *args], cwd=home, env=env, close_fds=True,
                            preexec_fn=None if control else process_limits, stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)


def check_loopback(listener):
    """Confirm this very listener is reachable and received no unapproved connection."""
    if select.select([listener], [], [], 0)[0]:
        raise PermissionError("isolated worker reached a loopback endpoint")
    with socket.socket() as client:
        client.settimeout(1)
        client.connect(listener.getsockname())
        accepted, peer = listener.accept()
        with accepted:
            if peer != client.getsockname():
                raise PermissionError("unexpected loopback peer")
    if select.select([listener], [], [], 0)[0]:
        raise PermissionError("unexpected late network delivery")


@contextmanager
def admitted_worker(worker, mode, *, sid=None, report=False, check=None):
    """Yield one verified fixture worker, then close its pipes and reap on every exit."""
    control = mode == "control"
    if not supported():
        raise PermissionError("no tested isolation backend")
    if check is not None:
        check()
    win = sys.platform == "win32"
    with socket.socket() as listener, ExitStack() as endpoints:
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        args = [mode, str(listener.getsockname()[1])]
        if win:
            receiver = endpoints.enter_context(windows.endpoints(listener))
            args.append(str(receiver.getsockname()[1]))
        else:
            listener.settimeout(1)
            check_loopback(listener)
        with start_worker(worker, args, control=control, sid=sid) as child:
            try:
                permissions = read_pipe(child.stdout, 4 if win else 3, check=check)
                if control:
                    if child.wait(timeout=3):
                        raise RuntimeError("failed control process")
                    accepted, _ = listener.accept()
                    accepted.close()
                    if win:
                        if receiver.recvfrom(2)[0] != b"W":
                            raise RuntimeError("control datagram missing")
                    yield child, permissions
                    return
                if not permissions:
                    raise RuntimeError(f"sandbox or native worker failed to start (exit {child.wait(timeout=3)})")
                expected = (b"DDDD", b"DDDA", b"DDTD", b"DDTA") if win else (b"DDD",)
                if permissions not in expected:
                    observed = "".join(chr(p) if p in b"ADT?" else "?" for p in permissions)
                    raise PermissionError("expected OS denial of adjacent read, write and network isolation"
                                          f" (received {observed})")
                if win:
                    windows.verify_no_delivery(listener, receiver, sid)
                    if report:
                        tcp = "denied" if permissions[2:3] == b"D" else "timed out"
                        udp = "denied" if permissions[3:] == b"D" else "locally queued"
                        print(f"M0-6e AppContainer SID verified, no capabilities or loopback exemption, "
                              f"TCP {tcp}, UDP {udp}, neither delivered, both controls reached", flush=True)
                else:
                    check_loopback(listener)
                if check is not None:
                    check()
                yield child, permissions
            finally:
                if child.poll() is None:
                    child.kill()
                child.wait(timeout=3)


def convert(worker, mode, pixels=RGB, *, sid=None, report=False, check=None):
    if len(pixels) != 12:
        raise ValueError("invalid input size")
    if mode not in ("control", "convert", "cancel", "timeout", "partial", "overrun",
                    "short", "malformed", "flood", "stall"):
        raise ValueError("unreviewed operation")
    case = "wait" if mode in ("cancel", "timeout") else mode
    with admitted_worker(worker, case, sid=sid, report=report, check=check) as (child, permissions):
        if mode == "control":
            return permissions
        child.stdin.write(pixels)
        child.stdin.close()
        if mode in ("cancel", "timeout"):
            if read_pipe(child.stdout, 1, check=check) != b"W":
                raise RuntimeError("worker did not acknowledge the input")
            if mode == "cancel":
                child.terminate()
                return child.wait(timeout=3)
            read_pipe(child.stdout, 1, timeout=0.05, phase="conversion", check=check)
            raise RuntimeError("expected a deadline overrun")
        output = read_pipe(child.stdout, len(GRAYMAP) + 1, check=check)
        if len(output) > len(GRAYMAP):
            raise ValueError("excess output")
        if child.wait(timeout=3):
            raise ChildProcessError(f"worker exit {child.returncode}")
        if check is not None:
            check()
        if len(output) != len(GRAYMAP):
            raise ValueError("short output")
        if not output.startswith(HEADER):
            raise ValueError("wrong graymap header")
        return output


class AdmissionTests(unittest.TestCase):
    def test_denied_or_unknown_job_cannot_start_a_worker(self):
        def revoked():
            raise PermissionError("job withdrawn")

        with patch(f"{__name__}.supported", return_value=True), patch(f"{__name__}.start_worker") as start:
            with self.assertRaisesRegex(PermissionError, "job withdrawn"):
                convert(Path("unused"), "convert", check=revoked)
            with self.assertRaisesRegex(ValueError, "unreviewed operation"):
                convert(Path("unused"), "unknown")
            start.assert_not_called()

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

    def test_linux_landlock_and_seccomp_bpf_policy_admission(self):
        for arch in ("x86_64", "aarch64"):
            raw, count = linux_bpf_program(arch)
            self.assertEqual(len(raw), count * 8)
            self.assertGreaterEqual(count, 18)
        with self.assertRaisesRegex(PermissionError, "unsupported Linux seccomp arch"):
            linux_bpf_program("riscv64")
        with (patch.object(sys, "platform", "linux"),
              patch(f"{__name__}.linux_landlock_abi", return_value=0),
              patch.object(subprocess, "Popen") as start):
            self.assertFalse(supported())
            with self.assertRaisesRegex(PermissionError, "no tested isolation"):
                convert(Path("unused"), "convert")
            start.assert_not_called()

    def test_windows_launch_failure_never_retries_unconfined(self):
        with (patch.object(sys, "platform", "win32"), patch.object(socket, "socket"),
              patch.object(subprocess, "Popen") as raw, patch(f"{__name__}.windows", create=True) as backend):
            backend.process.side_effect = PermissionError("AppContainer blocked")
            with self.assertRaisesRegex(PermissionError, "AppContainer blocked"):
                convert(Path("unused.exe"), "convert")
            backend.process.assert_called_once()
            raw.assert_not_called()

    def test_missing_ambiguous_or_partial_denial_never_receives_input(self):
        for answer in (b"", b"D", b"DD?", b"DDT", b"DDT?", b"ADDD", b"DADD", b"DDAD", b"AAAA"):
            with (self.subTest(answer=answer), patch.object(sys, "platform", "win32"),
                  patch.object(socket, "socket"), patch(f"{__name__}.windows", create=True) as backend,
                  patch(f"{__name__}.read_pipe", return_value=answer)):
                with self.assertRaises(PermissionError if answer else RuntimeError):
                    convert(Path("unused.exe"), "convert")
                child = backend.process.return_value.__enter__.return_value
                child.stdin.write.assert_not_called()
                child.wait.assert_called_with(timeout=3)

    def test_timeout_without_independent_network_evidence_cannot_grant_input(self):
        for error in (TimeoutError("control unavailable"), PermissionError("packet delivered")):
            with (self.subTest(error=error), patch.object(sys, "platform", "win32"),
                  patch.object(socket, "socket"), patch(f"{__name__}.windows", create=True) as backend,
                  patch(f"{__name__}.read_pipe", return_value=b"DDTA")):
                backend.verify_no_delivery.side_effect = error
                with self.assertRaisesRegex(type(error), str(error)):
                    convert(Path("unused.exe"), "convert")
                backend.process.return_value.__enter__.return_value.stdin.write.assert_not_called()

    if sys.platform == "win32":
        def test_stop_requires_confirmed_exit_on_access_denied(self):
            api = windows._winapi
            for method, code in (("terminate", windows.CANCELLED), ("kill", windows.ABORTED)):
                child = windows.Child(41, None, None)
                denied = PermissionError(13, "exit in progress", None, 5)
                with (self.subTest(method=method), patch.object(api, "TerminateProcess", side_effect=denied) as stop,
                      patch.object(api, "WaitForSingleObject", side_effect=[api.WAIT_TIMEOUT, api.WAIT_OBJECT_0]) as wait,
                      patch.object(api, "GetExitCodeProcess", return_value=17) as status):
                    self.assertIsNone(child.poll())
                    getattr(child, method)()
                    child.reap()
                    stop.assert_called_once_with(41, code)
                    wait.assert_called_with(41, 1000)
                    status.assert_called_once_with(41)
                    self.assertEqual(child.returncode, 17)

        def test_live_or_unrelated_denial_is_not_a_successful_stop(self):
            api = windows._winapi
            for error in (5, 32):
                child = windows.Child(42, None, None)
                denied = PermissionError(13, "still active", None, error)
                with (self.subTest(error=error), patch.object(api, "TerminateProcess", side_effect=denied),
                      patch.object(api, "WaitForSingleObject", return_value=api.WAIT_TIMEOUT) as wait,
                      patch.object(api, "GetExitCodeProcess") as status):
                    with self.assertRaises(PermissionError) as caught:
                        child.kill()
                    self.assertIs(caught.exception, denied)
                    self.assertIsNone(child.returncode)
                    status.assert_not_called()
                    if error == 5:
                        wait.assert_called_once_with(42, 1000)
                    else:
                        wait.assert_not_called()

        def test_existing_or_unavailable_profile_is_never_reused_or_deleted(self):
            for result in (0x800700B7, 0x80070005):
                with (self.subTest(result=result), patch.object(windows, "create_profile", return_value=result),
                      patch.object(windows, "delete_profile") as delete, patch.object(windows, "grant_fixture") as grant):
                    with self.assertRaisesRegex(PermissionError, "fresh AppContainer"):
                        with windows.profile(Path("unused.exe")):
                            self.fail("accepted an unowned identity")
                    delete.assert_not_called()
                    grant.assert_not_called()


class NativeTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not supported():
            raise unittest.SkipTest("M0-6e native isolation not available here")
        home = Path(cls.enterClassContext(tempfile.TemporaryDirectory())).resolve()
        (home / "neighbor").write_bytes(b"unrelated")
        cls.worker = home / ("tile.exe" if sys.platform == "win32" else "tile")
        subprocess.run(["rustc", "--edition=2024", "-Dwarnings", "-Copt-level=s", "-Cstrip=symbols",
                        FIXTURE, "-o", cls.worker], cwd=ROOT, check=True, timeout=60,
                       env=dict(os.environ, RUSTUP_AUTO_INSTALL="0"))
        cls.sid = cls.enterClassContext(windows.profile(cls.worker)) if sys.platform == "win32" else None

    def convert(self, mode):
        return convert(self.worker, mode, sid=self.sid)

    def test_requires_actual_denials_before_receiving_input(self):
        self.assertEqual(self.convert("control"), b"AAAA" if sys.platform == "win32" else b"AAA")
        original = start_worker
        with patch(f"{__name__}.start_worker",
                   side_effect=lambda worker, args, **kw: original(worker, args, control=True)):
            with self.assertRaisesRegex(PermissionError, "OS denial"):
                self.convert("convert")
        started = time.monotonic()
        self.assertEqual(convert(self.worker, "convert", sid=self.sid, report=__name__ == "__main__"), GRAYMAP)
        if __name__ == "__main__":
            elapsed = (time.monotonic() - started) * 1000
            print(f"M0-6e {sys.platform} synthetic worker {self.worker.stat().st_size} bytes, "
                  f"adjacent read/write denied, launch through cleanup {elapsed:.1f} ms", flush=True)

    def test_endpoint_delivery_beats_a_false_denial_receipt(self):
        original, read = start_worker, read_pipe

        def false_denial(*args, **kw):
            self.assertEqual(read(*args, **kw), b"AAAA" if sys.platform == "win32" else b"AAA")
            return b"DDDD" if sys.platform == "win32" else b"DDD"

        with (patch(f"{__name__}.start_worker", side_effect=lambda worker, args, **kw:
                    original(worker, args, control=True)),
              patch(f"{__name__}.read_pipe", side_effect=false_denial)):
            with self.assertRaisesRegex(PermissionError, "reached a loopback endpoint"):
                self.convert("convert")

    def test_withdrawal_after_handshake_before_input_during_wait_and_before_delivery(self):
        original, read = start_worker, read_pipe
        children, writes = [], []

        @contextmanager
        def observe(*args, **kw):
            with original(*args, **kw) as child:
                children.append(child)
                write = child.stdin.write

                def record(data):
                    writes.append(bytes(data))
                    return write(data)

                with patch.object(child.stdin, "write", side_effect=record):
                    yield child

        def exercise(when):
            admitted = False
            waiting = 0

            def observed_read(*args, **kw):
                nonlocal admitted
                result = read(*args, **kw)
                admitted = True
                return result

            def check():
                nonlocal waiting
                if not admitted:
                    return
                if children[-1].stdin.closed:
                    waiting += 1
                if (when == "handshake" or (when == "waiting" and waiting >= 2)
                        or (when == "finished" and children[-1].returncode == 0)):
                    raise PermissionError("job withdrawn")

            writes.clear()
            mode = "stall" if when == "waiting" else "convert"
            with (patch(f"{__name__}.read_pipe", side_effect=observed_read),
                  self.assertRaisesRegex(PermissionError, "job withdrawn")):
                convert(self.worker, mode, sid=self.sid, check=check)
            self.assertEqual(writes, [] if when == "handshake" else [RGB])
            self.assertIsNotNone(children[-1].returncode)
            self.assertTrue(children[-1].stdin.closed and children[-1].stdout.closed)

        with patch(f"{__name__}.start_worker", new=observe):
            for when in ("handshake", "waiting", "finished"):
                with self.subTest(when=when):
                    exercise(when)
        self.assertEqual(len(children), 3)
        self.assertEqual(children[1].returncode, windows.ABORTED if sys.platform == "win32" else -signal.SIGKILL)
        self.assertEqual(children[2].returncode, 0)
        self.assertEqual(self.convert("convert"), GRAYMAP)

    @contextmanager
    def observe_cleanup(self, expected):
        original = start_worker
        children = []

        @contextmanager
        def observe(*args, **kwargs):
            with original(*args, **kwargs) as child:
                children.append(child)
                yield child

        if sys.platform == "win32":
            # A process-wide count includes unrelated handles and can even hide
            # a leak. Observe each launch, including failures before process yields.
            reap, verify, endpoints = windows.Child.reap, windows.require_closed, windows.endpoints
            api = windows._winapi
            released, sockets = [], []

            @contextmanager
            def observe_endpoints(listener):
                with endpoints(listener) as receiver:
                    sockets.extend((listener, receiver))
                    yield receiver

            def record(role, handle):
                verify(role, handle)
                released.append(role)

            def confirm(child):
                reap(child)
                self.assertEqual(api.WaitForSingleObject(child.handle, 0), api.WAIT_OBJECT_0)
                self.assertEqual(api.GetExitCodeProcess(child.handle), child.returncode)
                children.append(child)
                released.append("exit")

            with (patch.object(windows, "endpoints", new=observe_endpoints),
                  patch.object(windows.Child, "reap", new=confirm),
                  patch.object(windows, "require_closed", new=record)):
                yield children
            self.assertEqual([s.fileno() for s in sockets], [-1, -1] * expected)
            self.assertEqual(released, ["token", "worker stderr", "worker stdout", "worker stdin",
                                        "exit", "thread", "process", "job"] * expected)
        else:
            with patch(f"{__name__}.start_worker", new=observe):
                yield children
        self.assertEqual(len(children), expected)
        for child in children:
            self.assertTrue(child.stdin.closed and child.stdout.closed)
            self.assertIsNotNone(child.returncode)
            if sys.platform == "win32":
                self.assertTrue(child.stdin.closefd and child.stdout.closefd)
            else:
                with self.assertRaises(ChildProcessError):
                    os.waitpid(child.pid, os.WNOHANG)

    def test_cleanup_after_abort_timeout_and_output_faults(self):
        win = sys.platform == "win32"
        if win:
            self.assertEqual(self.convert("convert"), GRAYMAP)
        with self.observe_cleanup(8) as children:
            self.assertEqual(self.convert("cancel"), windows.CANCELLED if win else -signal.SIGTERM)
            with self.assertRaisesRegex(TimeoutError, "conversion overdue"):
                self.convert("timeout")
            self.assertEqual(children[-1].returncode, windows.ABORTED if win else -signal.SIGKILL)
            with self.assertRaisesRegex(ChildProcessError, "exit 17"):
                self.convert("partial")
            with self.assertRaisesRegex(ValueError, "excess output"):
                self.convert("flood")
            self.assertEqual(children[-1].returncode, windows.ABORTED if win else -signal.SIGKILL)
            for mode, error in (("overrun", "excess output"), ("short", "short output"),
                                ("malformed", "wrong graymap header")):
                with self.assertRaisesRegex(ValueError, error):
                    self.convert(mode)
            self.assertEqual(self.convert("convert"), GRAYMAP)
        self.assertEqual((self.worker.parent / "neighbor").read_bytes(), b"unrelated")
        if __name__ == "__main__":
            verified = ", verified each worker's token, pipes, sockets, thread, process and job closure" if win else ""
            print(f"M0-6e reaped {len(children)} workers, exits {[c.returncode for c in children]}{verified}",
                  flush=True)

    if sys.platform == "win32":
        def test_closing_another_job_cannot_hide_an_open_handle(self):
            first = windows.checked(windows.create_job(None, None))
            try:
                other = windows.checked(windows.create_job(None, None))
                windows.close_handle("other job", other)
                with self.assertRaisesRegex(AssertionError, "job handle still open"):
                    windows.require_closed("job", first)
            finally:
                windows.close_handle("job", first)

        def test_unverified_suspended_worker_is_reaped(self):
            self.assertEqual(self.convert("convert"), GRAYMAP)
            with (self.observe_cleanup(1) as children, patch.object(windows, "equal_sid", return_value=False),
                  patch.object(windows, "resume") as resume):
                with self.assertRaisesRegex(PermissionError, "AppContainer SID"):
                    self.convert("convert")
                resume.assert_not_called()
            self.assertEqual(children[0].returncode, windows.ABORTED)
            self.assertEqual(self.convert("convert"), GRAYMAP)
            if __name__ == "__main__":
                print(f"M0-6e SID rejected before resume, exit {children[0].returncode}, worker handles closed",
                      flush=True)


if __name__ == "__main__":
    # The direct probe must not return success for an unsupported platform.
    if not supported():
        sys.exit("M0-6e blocked: no tested native isolation backend")
    unittest.main()
