"""Windows-only launcher for the synthetic M0-6e worker. One disposable AppContainer."""
from contextlib import ExitStack, contextmanager
import ctypes as c
from ctypes.wintypes import BOOL, DWORD, HANDLE, LPCWSTR, LPVOID, LPWSTR, WORD
import msvcrt
import os
from pathlib import Path
import select
import socket
import subprocess
import uuid
import _winapi


CANCELLED = 1223  # ERROR_CANCELLED
ABORTED = 1067  # ERROR_PROCESS_ABORTED
KERNEL = c.WinDLL("kernel32", use_last_error=True)
SECURITY = c.WinDLL("advapi32", use_last_error=True)
USERENV = c.WinDLL("userenv", use_last_error=True)
NETISO = c.WinDLL("api-ms-win-net-isolation-l1-1-0.dll", use_last_error=True)
SIZE = c.c_size_t


class StartupInfoEx(c.Structure):
    _fields_ = [
        ("cb", DWORD), ("reserved", LPWSTR), ("desktop", LPWSTR), ("title", LPWSTR),
        ("geometry_and_fill", DWORD * 7), ("flags", DWORD), ("show", WORD),
        ("reserved_size", WORD), ("reserved_bytes", LPVOID),
        ("stdin", HANDLE), ("stdout", HANDLE), ("stderr", HANDLE), ("attributes", LPVOID),
    ]


class ProcessInfo(c.Structure):
    _fields_ = [("process", HANDLE), ("thread", HANDLE), ("pid", DWORD), ("tid", DWORD)]


class Capabilities(c.Structure):
    _fields_ = [("sid", LPVOID), ("grants", LPVOID), ("count", DWORD), ("reserved", DWORD)]


class SidAndAttributes(c.Structure):
    _fields_ = [("sid", LPVOID), ("attributes", DWORD)]


class JobLimits(c.Structure):
    # JOBOBJECT_EXTENDED_LIMIT_INFORMATION, including basic limits and IO_COUNTERS.
    _fields_ = [
        ("cpu_times", c.c_int64 * 2), ("flags", DWORD), ("working_set", SIZE * 2),
        ("processes", DWORD), ("affinity", SIZE), ("priority", DWORD), ("scheduling", DWORD),
        ("io", c.c_uint64 * 6), ("process_memory", SIZE), ("job_memory", SIZE),
        ("peak_memory", SIZE * 2),
    ]


def bind(library, name, result, *arguments):
    fn = getattr(library, name)
    fn.restype, fn.argtypes = result, arguments
    return fn


create_profile = bind(USERENV, "CreateAppContainerProfile", c.c_long, LPCWSTR, LPCWSTR, LPCWSTR,
                      LPVOID, DWORD, LPVOID)
delete_profile = bind(USERENV, "DeleteAppContainerProfile", c.c_long, LPCWSTR)
free_sid = bind(SECURITY, "FreeSid", LPVOID, LPVOID)
sid_string = bind(SECURITY, "ConvertSidToStringSidW", BOOL, LPVOID, LPVOID)
local_free = bind(KERNEL, "LocalFree", LPVOID, LPVOID)
create_job = bind(KERNEL, "CreateJobObjectW", HANDLE, LPVOID, LPCWSTR)
set_limits = bind(KERNEL, "SetInformationJobObject", BOOL, HANDLE, DWORD, LPVOID, DWORD)
is_member = bind(KERNEL, "IsProcessInJob", BOOL, HANDLE, HANDLE, LPVOID)
init_list = bind(KERNEL, "InitializeProcThreadAttributeList", BOOL, LPVOID, DWORD, DWORD, LPVOID)
set_attribute = bind(KERNEL, "UpdateProcThreadAttribute", BOOL, LPVOID, DWORD, SIZE, LPVOID, SIZE, LPVOID, LPVOID)
free_list = bind(KERNEL, "DeleteProcThreadAttributeList", None, LPVOID)
create_process = bind(KERNEL, "CreateProcessW", BOOL, LPCWSTR, LPWSTR, LPVOID, LPVOID, BOOL, DWORD,
                      LPVOID, LPCWSTR, LPVOID, LPVOID)
open_token = bind(SECURITY, "OpenProcessToken", BOOL, HANDLE, DWORD, LPVOID)
token_info = bind(SECURITY, "GetTokenInformation", BOOL, HANDLE, DWORD, LPVOID, DWORD, LPVOID)
equal_sid = bind(SECURITY, "EqualSid", BOOL, LPVOID, LPVOID)
resume = bind(KERNEL, "ResumeThread", DWORD, HANDLE)
handle_info = bind(KERNEL, "GetHandleInformation", BOOL, HANDLE, LPVOID)
loopback_exemptions = bind(NETISO, "NetworkIsolationGetAppContainerConfig", DWORD, LPVOID, LPVOID)


def checked(result):
    if not result:
        raise c.WinError(c.get_last_error())
    return result


def require_closed(role, handle):
    # Check the exact handle immediately, before another launch can reuse its value.
    flags = DWORD()
    if handle_info(handle, c.byref(flags)):
        raise AssertionError(f"{role} handle still open")
    error = c.get_last_error()
    if error != 6:  # ERROR_INVALID_HANDLE
        raise c.WinError(error)


def close_handle(role, handle):
    _winapi.CloseHandle(handle)
    require_closed(role, handle)


def close_inherited(role, fd):
    handle = msvcrt.get_osfhandle(fd)
    os.close(fd)
    require_closed(role, handle)


def available(pipe):
    try:
        return _winapi.PeekNamedPipe(msvcrt.get_osfhandle(pipe.fileno()), 0)[0]
    except BrokenPipeError:
        return None


@contextmanager
def profile(worker):
    # A derived SID alone cannot launch the probe on Windows 10 build 19045.
    # Never attach to or remove a pre-existing profile, even on a name collision.
    name = "iris.next.probe." + uuid.uuid4().hex
    sid = LPVOID()
    result = create_profile(name, "Iris Next test", "Temporary M0-6e fixture", None, 0, c.byref(sid))
    if result != 0:
        raise PermissionError(f"cannot create a fresh AppContainer (HRESULT {result & 0xffffffff:#x})")
    try:
        if not sid.value:
            raise PermissionError("missing AppContainer SID")
        grant_fixture(worker, sid)
        yield sid
    finally:
        if sid.value:
            free_sid(sid)
        result = delete_profile(name)
        if result != 0:
            raise RuntimeError(f"DeleteAppContainerProfile({name!r}) failed (HRESULT {result & 0xffffffff:#x}). "
                               "Retry that call for this test profile only after checking worker exit.")


def grant_fixture(worker, sid):
    # Only these two temporary objects. No inheritable ACE, no grant to the
    # adjacent file, user profile, system directories or ALL APPLICATION PACKAGES.
    text = LPWSTR()
    checked(sid_string(sid, c.byref(text)))
    try:
        grant = f"*{text.value}:(RX)"
    finally:
        local_free(text)
    tool = Path(os.environ["SystemRoot"]) / "System32" / "icacls.exe"
    for path in (worker.parent, worker):
        if subprocess.run([tool, path, "/grant:r", grant], stdin=subprocess.DEVNULL,
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=5).returncode:
            raise PermissionError("cannot grant the probe SID read/execute access to its fixture")


def verify_no_exemption(sid):
    count = DWORD()
    entries = c.POINTER(SidAndAttributes)()
    status = loopback_exemptions(c.byref(count), c.byref(entries))
    if status:
        raise c.WinError(status)
    try:
        if count.value and not entries:
            raise PermissionError("missing loopback exemption list")
        for i in range(count.value):
            if not entries[i].sid or equal_sid(entries[i].sid, sid):
                raise PermissionError("cannot exclude an AppContainer loopback exemption")
    finally:
        if entries and local_free(entries):
            raise c.WinError(c.get_last_error())


def check_endpoints(listener, receiver):
    # Exercise these same ports from outside the container, not just an unrelated control run.
    with socket.socket() as client, socket.socket(type=socket.SOCK_DGRAM) as sender:
        client.settimeout(1)
        client.connect(listener.getsockname())
        accepted, peer = listener.accept()
        with accepted:
            if peer != client.getsockname():
                raise PermissionError("unexpected TCP connection to the test listener")
        sender.bind(("127.0.0.1", 0))
        sender.sendto(b"C", receiver.getsockname())
        data, peer = receiver.recvfrom(2)
        if data != b"C" or peer != sender.getsockname():
            raise PermissionError("unexpected UDP delivery to the test receiver")


@contextmanager
def endpoints(listener):
    with socket.socket(type=socket.SOCK_DGRAM) as receiver:
        receiver.bind(("127.0.0.1", 0))
        listener.settimeout(1)
        receiver.settimeout(1)
        check_endpoints(listener, receiver)
        yield receiver


def verify_no_delivery(listener, receiver, sid):
    # The token and job were checked while suspended. Recheck exemptions after
    # the actual attempts. A timeout alone, or an unreachable control, fails.
    verify_no_exemption(sid)
    if select.select([listener, receiver], [], [], 0.05)[0]:
        raise PermissionError("isolated worker reached a loopback endpoint")
    check_endpoints(listener, receiver)
    if select.select([listener, receiver], [], [], 0)[0]:
        raise PermissionError("unexpected late network delivery")


def verify_isolation(process, job, sid):
    member = BOOL()
    checked(is_member(process, job, c.byref(member)))
    if not member.value:
        raise PermissionError("probe worker outside its job")
    token = HANDLE()
    checked(open_token(process, 8, c.byref(token)))  # TOKEN_QUERY
    try:
        length = DWORD()
        data = c.create_string_buffer(256)
        checked(token_info(token, 31, data, len(data), c.byref(length)))  # TokenAppContainerSid
        actual = LPVOID.from_buffer(data).value
        if not actual or not equal_sid(actual, sid):
            raise PermissionError("wrong or missing AppContainer SID")
        checked(token_info(token, 30, data, len(data), c.byref(length)))  # TokenCapabilities
        if DWORD.from_buffer(data).value:
            raise PermissionError("unexpected AppContainer capabilities")
        verify_no_exemption(sid)
    finally:
        close_handle("token", token.value)


def launch(worker, args, env, handles, job, sid):
    # Atomically restrict handle inheritance, security capabilities and job
    # membership. Missing attribute support is fatal, including under a parent job.
    attributes = (
        (0x20002, (HANDLE * 3)(*handles)),  # HANDLE_LIST
        (0x20009, Capabilities(sid=sid)),  # SECURITY_CAPABILITIES, no network grants
        (0x2000D, HANDLE(job)),  # JOB_LIST
    )
    size = SIZE()
    init_list(None, len(attributes), 0, c.byref(size))
    if c.get_last_error() != 122 or not size.value:  # ERROR_INSUFFICIENT_BUFFER
        raise c.WinError(c.get_last_error())
    buffer = c.create_string_buffer(size.value)
    checked(init_list(buffer, len(attributes), 0, c.byref(size)))
    try:
        for key, value in attributes:
            checked(set_attribute(buffer, 0, key, c.byref(value), c.sizeof(value), None, None))
        startup = StartupInfoEx(cb=c.sizeof(StartupInfoEx), flags=0x100, stdin=handles[0],
                                stdout=handles[1], stderr=handles[2], attributes=c.addressof(buffer))
        line = c.create_unicode_buffer(subprocess.list2cmdline([str(worker), *args]))
        block = c.create_unicode_buffer("".join(f"{key}={env[key]}\0" for key in sorted(env, key=str.upper)))
        info = ProcessInfo()
        # CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW
        flags = 0x4 | 0x400 | 0x80000 | 0x8000000
        checked(create_process(str(worker), line, None, None, True, flags, block, str(worker.parent),
                               c.byref(startup), c.byref(info)))
        return info
    finally:
        free_list(buffer)


class Child:
    def __init__(self, handle, stdin, stdout):
        self.handle = handle
        self.stdin, self.stdout = stdin, stdout
        self.returncode = None

    def poll(self):
        if self.returncode is None and _winapi.WaitForSingleObject(self.handle, 0) == _winapi.WAIT_OBJECT_0:
            self.returncode = _winapi.GetExitCodeProcess(self.handle)
        return self.returncode

    def wait(self, timeout):
        if _winapi.WaitForSingleObject(self.handle, int(timeout * 1000)) != _winapi.WAIT_OBJECT_0:
            raise TimeoutError("worker exit overdue")
        return self.poll()

    def _stop(self, code):
        if self.returncode is not None:
            return
        try:
            _winapi.TerminateProcess(self.handle, code)
        except PermissionError as error:
            # Termination can be in progress before the handle is signaled.
            # Accept that race only after a confirmed exit of this exact process.
            if (error.winerror != 5 or
                    _winapi.WaitForSingleObject(self.handle, 1000) != _winapi.WAIT_OBJECT_0):
                raise
            self.returncode = _winapi.GetExitCodeProcess(self.handle)

    def terminate(self):
        self._stop(CANCELLED)

    def kill(self):
        self._stop(ABORTED)

    def reap(self):
        # Also runs on a failed token check, before the main thread has started.
        if self.poll() is None:
            self.kill()
            self.wait(timeout=3)


@contextmanager
def process(worker, args, env, sid):
    if not sid or not sid.value:
        raise PermissionError("no test AppContainer")
    with ExitStack() as owned:
        job = checked(create_job(None, None))
        owned.callback(close_handle, "job", job)
        # ACTIVE_PROCESS | JOB_MEMORY | KILL_ON_JOB_CLOSE
        limits = JobLimits(flags=0x8 | 0x200 | 0x2000, processes=1, job_memory=64 * 1024 * 1024)
        checked(set_limits(job, 9, c.byref(limits), c.sizeof(limits)))
        with ExitStack() as inherited:
            reader, writer = os.pipe()
            parent_in = owned.enter_context(os.fdopen(writer, "wb", buffering=0))
            inherited.callback(close_inherited, "worker stdin", reader)
            output, sender = os.pipe()
            parent_out = owned.enter_context(os.fdopen(output, "rb", buffering=0))
            inherited.callback(close_inherited, "worker stdout", sender)
            error = os.open(os.devnull, os.O_WRONLY | os.O_BINARY)
            inherited.callback(close_inherited, "worker stderr", error)
            handles = [msvcrt.get_osfhandle(fd) for fd in (reader, sender, error)]
            for handle in handles:
                os.set_handle_inheritable(handle, True)
            info = launch(worker, args, env, handles, job, sid)
            owned.callback(close_handle, "process", info.process)
            owned.callback(close_handle, "thread", info.thread)
            child = Child(info.process, parent_in, parent_out)
            owned.callback(child.reap)
            verify_isolation(info.process, job, sid)
            if resume(info.thread) != 1:
                raise RuntimeError("worker was not suspended exactly once")
        yield child
