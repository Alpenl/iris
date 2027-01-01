//! Cross-platform private per-job IPC channel between host and PDF worker.
//! Unix uses two separate anonymous `UnixStream::pair()` channels (stdin and
//! stdout) with bounded timeouts so `shutdown_write()` closes the dedicated
//! stdin writer instead of half-closing a shared socket (which hits a Darwin
//! `AF_UNIX` `shutdown(SHUT_WR)` lost-wakeup race against concurrent `read()`);
//! Windows uses an overlapped single-instance outbound pipe for `stdin`
//! (preventing deadlocks on stalled writes) plus a non-inheritable anonymous
//! pipe with `PeekNamedPipe` for `stdout`.
use std::io;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::platform::pdf) enum StdoutPoll {
    Empty,
    ReadyByte,
    Eof,
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
    };

    pub(crate) struct WorkerEndpoint {
        pub(super) stdin: UnixStream,
        pub(super) stdout: UnixStream,
    }

    impl WorkerEndpoint {
        pub(crate) fn into_stdio(self) -> io::Result<(std::process::Stdio, std::process::Stdio)> {
            use std::os::fd::OwnedFd;
            Ok((
                std::process::Stdio::from(OwnedFd::from(self.stdin)),
                std::process::Stdio::from(OwnedFd::from(self.stdout)),
            ))
        }
    }

    pub(in crate::platform::pdf) struct WorkerChannel {
        stdin_write: Option<UnixStream>,
        stdout_read: Option<UnixStream>,
    }

    impl WorkerChannel {
        pub(in crate::platform::pdf) fn pair(poll: Duration) -> io::Result<(Self, WorkerEndpoint)> {
            let (stdin_write, stdin) = UnixStream::pair()?;
            let (stdout_read, stdout) = UnixStream::pair()?;
            stdin_write.set_write_timeout(Some(poll))?;
            stdout_read.set_read_timeout(Some(poll))?;
            Ok((
                Self {
                    stdin_write: Some(stdin_write),
                    stdout_read: Some(stdout_read),
                },
                WorkerEndpoint { stdin, stdout },
            ))
        }

        pub(in crate::platform::pdf) fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self.stdout_read.as_mut() {
                Some(stream) => stream.read(buf),
                None => Ok(0),
            }
        }

        pub(in crate::platform::pdf) fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self.stdin_write.as_mut() {
                Some(stream) => stream.write(buf),
                None => Err(io::ErrorKind::BrokenPipe.into()),
            }
        }

        pub(in crate::platform::pdf) fn shutdown_write(&mut self) -> io::Result<()> {
            self.stdin_write = None;
            Ok(())
        }

        pub(in crate::platform::pdf) fn shutdown_both(&mut self) {
            self.stdin_write = None;
            self.stdout_read = None;
        }

        pub(in crate::platform::pdf) fn poll_stdout(&mut self) -> io::Result<StdoutPoll> {
            let Some(stream) = self.stdout_read.as_mut() else {
                return Ok(StdoutPoll::Eof);
            };
            stream.set_nonblocking(true)?;
            let res = stream.read(&mut [0u8; 1]);
            let restore = stream.set_nonblocking(false);
            let poll = match res {
                Ok(0) => Ok(StdoutPoll::Eof),
                Ok(_) => Ok(StdoutPoll::ReadyByte),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    Ok(StdoutPoll::Empty)
                }
                Err(e) => Err(e),
            };
            restore?;
            poll
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::{
        ffi::c_void,
        ptr::{null, null_mut},
        sync::atomic::{AtomicU64, Ordering},
    };
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED,
            ERROR_PIPE_CONNECTED, GENERIC_READ, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
            WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Security::SECURITY_ATTRIBUTES,
        Storage::FileSystem::{
            CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
            PIPE_ACCESS_OUTBOUND, ReadFile, WriteFile,
        },
        System::{
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, CreatePipe, PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_TYPE_BYTE, PeekNamedPipe,
            },
            Threading::{CreateEventW, ResetEvent, WaitForSingleObject},
        },
    };

    static PIPE_SEQ: AtomicU64 = AtomicU64::new(1);

    pub(crate) struct OwnedHandle(pub(crate) HANDLE);

    // SAFETY: Win32 pipe/event handles are process-global kernel objects safe to move across threads.
    unsafe impl Send for OwnedHandle {}
    // SAFETY: Synchronized via `&mut` or single ownership.
    unsafe impl Sync for OwnedHandle {}

    impl OwnedHandle {
        pub(crate) fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: owned Win32 kernel handle.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    pub(crate) struct WorkerEndpoint {
        pub(crate) stdin_read: OwnedHandle,
        pub(crate) stdout_write: OwnedHandle,
    }

    pub(in crate::platform::pdf) struct WorkerChannel {
        stdin_write: Option<OwnedHandle>,
        stdout_read: Option<OwnedHandle>,
        write_event: OwnedHandle,
        poll_ms: u32,
    }

    fn pipe_name_wide() -> Vec<u16> {
        let pid = std::process::id();
        let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tick = std::time::Instant::now().elapsed().as_nanos();
        let name = format!(r"\\.\pipe\iris-pdf-{pid}-{seq}-{tick:x}");
        name.encode_utf16().chain(std::iter::once(0)).collect()
    }

    impl WorkerChannel {
        pub(in crate::platform::pdf) fn pair(poll: Duration) -> io::Result<(Self, WorkerEndpoint)> {
            // Non-inheritable by default; launcher explicitly marks child handles
            // inheritable and restricts inheritance via PROC_THREAD_ATTRIBUTE_HANDLE_LIST.
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: null_mut(),
                bInheritHandle: 0,
            };

            // SAFETY: creates an unnamed manual-reset event for overlapped pipe ops.
            let event = unsafe { CreateEventW(null(), 1, 0, null()) };
            if event.is_null() {
                return Err(io::Error::last_os_error());
            }
            let write_event = OwnedHandle(event);

            // 1) Overlapped single-instance pipe for parent -> child stdin.
            let name = pipe_name_wide();
            // SAFETY: valid NUL-terminated pipe name and security attributes.
            let stdin_server = unsafe {
                CreateNamedPipeW(
                    name.as_ptr(),
                    PIPE_ACCESS_OUTBOUND | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                    PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
                    1,
                    64 * 1024,
                    0,
                    0,
                    &sa,
                )
            };
            if stdin_server == INVALID_HANDLE_VALUE || stdin_server.is_null() {
                return Err(io::Error::last_os_error());
            }
            let stdin_write = OwnedHandle(stdin_server);

            // Put the overlapped server pipe into listening state BEFORE connecting
            // the client end so subsequent WriteFile calls never hit ERROR_PIPE_LISTENING.
            let mut connect_ov: OVERLAPPED = unsafe { std::mem::zeroed() };
            connect_ov.hEvent = write_event.raw();
            // SAFETY: valid overlapped named pipe server handle and pinned OVERLAPPED.
            let pending_connect =
                if unsafe { ConnectNamedPipe(stdin_write.raw(), &mut connect_ov) } == 0 {
                    let err = unsafe { GetLastError() };
                    if err == ERROR_IO_PENDING {
                        true
                    } else if err == ERROR_PIPE_CONNECTED {
                        false
                    } else {
                        return Err(io::Error::from_raw_os_error(err as i32));
                    }
                } else {
                    false
                };

            // Connect the single client end immediately inside the host process;
            // the AppContainer child receives only the pre-connected handle.
            // SAFETY: valid pipe name; connects synchronously to the single instance above.
            let stdin_client = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ,
                    0,
                    &sa,
                    OPEN_EXISTING,
                    0,
                    null_mut(),
                )
            };
            if stdin_client == INVALID_HANDLE_VALUE || stdin_client.is_null() {
                let err = io::Error::last_os_error();
                if pending_connect {
                    // SAFETY: cancel pending ConnectNamedPipe before `connect_ov` drops.
                    unsafe {
                        CancelIoEx(stdin_write.raw(), &connect_ov);
                        let mut dummy: u32 = 0;
                        let _ = GetOverlappedResult(stdin_write.raw(), &connect_ov, &mut dummy, 1);
                    }
                }
                return Err(err);
            }
            let stdin_read = OwnedHandle(stdin_client);
            if pending_connect {
                let mut dummy: u32 = 0;
                // SAFETY: client connected above, so ConnectNamedPipe completes immediately.
                if unsafe { GetOverlappedResult(stdin_write.raw(), &connect_ov, &mut dummy, 1) }
                    == 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
            // SAFETY: leave write_event unsignaled before first read/write.
            unsafe {
                ResetEvent(write_event.raw());
            }

            // 2) Anonymous pipe for child -> parent stdout, polled via PeekNamedPipe.
            let mut out_read: HANDLE = null_mut();
            let mut out_write: HANDLE = null_mut();
            // SAFETY: valid out pointers and security attributes.
            if unsafe { CreatePipe(&mut out_read, &mut out_write, &sa, 64 * 1024) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let stdout_read = OwnedHandle(out_read);
            let stdout_write = OwnedHandle(out_write);

            let poll_ms = u32::try_from(poll.as_millis()).unwrap_or(15).max(1);
            Ok((
                Self {
                    stdin_write: Some(stdin_write),
                    stdout_read: Some(stdout_read),
                    write_event,
                    poll_ms,
                },
                WorkerEndpoint {
                    stdin_read,
                    stdout_write,
                },
            ))
        }

        pub(in crate::platform::pdf) fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let Some(handle) = self.stdout_read.as_ref() else {
                return Ok(0);
            };
            let mut avail: u32 = 0;
            // SAFETY: PeekNamedPipe never blocks and reports buffered bytes or EOF.
            let ok = unsafe {
                PeekNamedPipe(
                    handle.raw(),
                    null_mut(),
                    0,
                    null_mut(),
                    &mut avail,
                    null_mut(),
                )
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_BROKEN_PIPE {
                    return Ok(0);
                }
                return Err(io::Error::from_raw_os_error(err as i32));
            }
            if avail == 0 {
                // Brief wait so caller loop rechecks deadline/revocation/memory cleanly.
                // Reset first so a completed overlapped write cannot make this return immediately.
                // SAFETY: waiting on an unsignaled event for `poll_ms` acts as bounded poll.
                unsafe {
                    ResetEvent(self.write_event.raw());
                    WaitForSingleObject(self.write_event.raw(), self.poll_ms.min(5));
                }
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let want = (avail as usize).min(buf.len()).min(u32::MAX as usize) as u32;
            let mut read: u32 = 0;
            // SAFETY: `avail >= want` so ReadFile completes without blocking.
            let ok =
                unsafe { ReadFile(handle.raw(), buf.as_mut_ptr(), want, &mut read, null_mut()) };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_BROKEN_PIPE {
                    return Ok(0);
                }
                return Err(io::Error::from_raw_os_error(err as i32));
            }
            Ok(read as usize)
        }

        pub(in crate::platform::pdf) fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let Some(handle) = self.stdin_write.as_ref() else {
                return Err(io::ErrorKind::BrokenPipe.into());
            };
            let chunk_len = buf.len().min(64 * 1024) as u32;
            // SAFETY: ensure manual-reset overlapped event starts unsignaled.
            unsafe {
                ResetEvent(self.write_event.raw());
            }
            let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
            ov.hEvent = self.write_event.raw();
            let mut written: u32 = 0;
            // SAFETY: `ov` stays pinned on stack until synchronous completion or CancelIoEx + wait.
            let ok =
                unsafe { WriteFile(handle.raw(), buf.as_ptr(), chunk_len, &mut written, &mut ov) };
            if ok != 0 {
                return Ok(written as usize);
            }
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                return Err(io::Error::from_raw_os_error(err as i32));
            }
            // SAFETY: waiting on the overlapped event bounded by poll_ms.
            let wait = unsafe { WaitForSingleObject(self.write_event.raw(), self.poll_ms) };
            if wait == WAIT_OBJECT_0 {
                let mut transferred: u32 = 0;
                // SAFETY: event signaled; fetch final transfer count.
                if unsafe { GetOverlappedResult(handle.raw(), &ov, &mut transferred, 0) } != 0 {
                    return Ok(transferred as usize);
                }
                return Err(io::Error::last_os_error());
            }
            if wait == WAIT_TIMEOUT {
                // Cancel the in-flight write and wait synchronously for kernel completion
                // so `&ov` and `buf` are never touched after this function returns.
                // SAFETY: handle and &ov are valid for the active pending write.
                unsafe {
                    CancelIoEx(handle.raw(), &ov);
                }
                let mut transferred: u32 = 0;
                let completed =
                    unsafe { GetOverlappedResult(handle.raw(), &ov, &mut transferred, 1) };
                if completed != 0 && transferred > 0 {
                    return Ok(transferred as usize);
                }
                let final_err = unsafe { GetLastError() };
                if final_err == ERROR_OPERATION_ABORTED {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                return Err(io::Error::from_raw_os_error(final_err as i32));
            }
            // SAFETY: wait failed unexpectedly; ensure I/O is cancelled before returning.
            unsafe {
                CancelIoEx(handle.raw(), &ov);
                let mut transferred: u32 = 0;
                let _ = GetOverlappedResult(handle.raw(), &ov, &mut transferred, 1);
            }
            let _ = null::<c_void>();
            Err(io::Error::last_os_error())
        }

        pub(in crate::platform::pdf) fn shutdown_write(&mut self) -> io::Result<()> {
            self.stdin_write = None;
            Ok(())
        }

        pub(in crate::platform::pdf) fn shutdown_both(&mut self) {
            self.stdin_write = None;
            self.stdout_read = None;
        }

        pub(in crate::platform::pdf) fn poll_stdout(&mut self) -> io::Result<StdoutPoll> {
            let Some(handle) = self.stdout_read.as_ref() else {
                return Ok(StdoutPoll::Eof);
            };
            let mut avail: u32 = 0;
            // SAFETY: PeekNamedPipe never blocks and reports buffered bytes or broken pipe.
            let ok = unsafe {
                PeekNamedPipe(
                    handle.raw(),
                    null_mut(),
                    0,
                    null_mut(),
                    &mut avail,
                    null_mut(),
                )
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_BROKEN_PIPE {
                    return Ok(StdoutPoll::Eof);
                }
                return Err(io::Error::from_raw_os_error(err as i32));
            }
            Ok(if avail > 0 {
                StdoutPoll::ReadyByte
            } else {
                StdoutPoll::Empty
            })
        }
    }
}

#[cfg(windows)]
pub(crate) use imp::OwnedHandle;
pub(in crate::platform::pdf) use imp::WorkerChannel;
pub(crate) use imp::WorkerEndpoint;

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn shutdown_write_delivers_eof_reliably_after_large_writes() {
        use super::*;
        use std::io::{Read, Write};

        let payload = vec![0x5Au8; 256 * 1024];
        for _ in 0..32 {
            let (mut host, endpoint) = WorkerChannel::pair(Duration::from_millis(15)).unwrap();
            let (mut child_in, mut child_out) = (endpoint.stdin, endpoint.stdout);
            std::thread::scope(|s| {
                s.spawn(|| {
                    let mut rem = payload.len();
                    let mut buf = [0u8; 8192];
                    while rem > 0 {
                        let n = child_in.read(&mut buf[..rem.min(8192)]).unwrap();
                        assert!(n > 0, "unexpected early EOF with {rem} bytes left");
                        rem -= n;
                    }
                    assert_eq!(child_in.read(&mut [0u8; 1]).unwrap(), 0);
                    child_out.write_all(b"OK").unwrap();
                });
                let mut off = 0;
                while off < payload.len() {
                    match host.write(&payload[off..]) {
                        Ok(n) => off += n,
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::WouldBlock
                                    | io::ErrorKind::TimedOut
                                    | io::ErrorKind::Interrupted
                            ) => {}
                        Err(e) => panic!("write failed: {e}"),
                    }
                }
                host.shutdown_write().unwrap();
                let mut reply = [0u8; 2];
                let mut got = 0;
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                while got < 2 {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "timed out waiting for child reply after shutdown_write"
                    );
                    match host.read(&mut reply[got..]) {
                        Ok(0) => panic!("unexpected EOF before reply"),
                        Ok(n) => got += n,
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::WouldBlock
                                    | io::ErrorKind::TimedOut
                                    | io::ErrorKind::Interrupted
                            ) => {}
                        Err(e) => panic!("read failed: {e}"),
                    }
                }
                assert_eq!(&reply, b"OK");
            });
        }
    }
}
