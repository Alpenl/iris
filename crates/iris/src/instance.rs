//! Single-instance coordination across platforms.
//!
//! - Windows: per-session named mutex + named pipe (`iris-open-batch-v2-*`) forwards
//!   file opens to a running normal instance. Safe Mode launches detect an existing
//!   instance via the same mutex and return `InstanceOutcome::SafeModeConflict` without
//!   forwarding files or mutating config.
//! - macOS: LaunchServices handles ordinary file opens.
//! - Both platforms: after forwarding, a per-profile advisory lock excludes competing
//!   writers, including explicit CLI launches and isolated profiles.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

/// Process-global token-guarded single-instance resource slot.
///
/// Guarantees that any displaced or released resource is dropped **outside** the
/// internal mutex so slow teardowns (such as Windows named-pipe listener shutdown)
/// never block other callers or hold a global lock while sleeping.
struct TokenSlot<T> {
    next_token: AtomicU64,
    inner: Mutex<Option<(u64, T)>>,
}

impl<T> TokenSlot<T> {
    const fn new() -> Self {
        Self {
            next_token: AtomicU64::new(1),
            inner: Mutex::new(None),
        }
    }

    fn install(&self, value: T) -> u64 {
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let displaced = {
            let mut slot = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            slot.replace((token, value))
        };
        drop(displaced);
        token
    }

    fn release(&self) {
        let held = {
            let mut slot = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            slot.take()
        };
        drop(held);
    }

    fn release_token(&self, token: u64) {
        let held = {
            let mut slot = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if slot
                .as_ref()
                .is_some_and(|(held_token, _)| *held_token == token)
            {
                slot.take()
            } else {
                None
            }
        };
        drop(held);
    }

    #[cfg(target_os = "windows")]
    fn with_value_mut<R>(&self, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        let mut slot = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        slot.as_mut().map(|(_, value)| f(value))
    }
}

mod lockfile {
    use std::fs::{File, OpenOptions, TryLockError};
    use std::path::{Path, PathBuf};

    use super::TokenSlot;

    /// Stable 0-byte sibling lockfile inside the active Iris data directory.
    ///
    /// Held with an exclusive OS advisory lock (`File::try_lock`) while an instance runs.
    /// The OS kernel automatically releases the lock on process exit or crash (`SIGKILL`),
    /// so crashed instances never leave stale lockfiles blocking Safe Mode.
    pub(crate) const INSTANCE_LOCK_FILE_NAME: &str = ".iris-instance.lock";

    static PRIMARY_LOCK: TokenSlot<File> = TokenSlot::new();

    /// Holds an exclusive advisory OS lock on the instance lockfile.
    /// Dropping releases the lock immediately unless already released via
    /// [`crate::instance::release_primary_instance_lock`].
    #[derive(Debug)]
    pub(crate) struct InstanceLockGuard {
        primary_token: Option<u64>,
        #[cfg(test)]
        _local_file: Option<File>,
    }

    impl Drop for InstanceLockGuard {
        fn drop(&mut self) {
            if let Some(token) = self.primary_token.take() {
                PRIMARY_LOCK.release_token(token);
            }
        }
    }

    /// Outcome of probing or acquiring the advisory instance lockfile.
    #[derive(Debug)]
    pub(crate) enum InstanceLockOutcome {
        /// No other instance held the lock; this process now holds it.
        Acquired(InstanceLockGuard),
        /// Another Iris instance currently holds the advisory lockfile.
        AlreadyRunning,
        /// The data directory or lockfile could not be accessed (e.g. missing or read-only);
        /// callers should not misclassify this as a running-instance conflict.
        Unavailable,
    }

    /// Returns the advisory instance lockfile path inside the active Iris data directory
    /// (respecting `IRIS_SETTINGS` via `iris_base::fs_util::data_dir()`).
    fn instance_lock_path() -> Option<PathBuf> {
        iris_base::fs_util::data_dir().map(|dir| dir.join(INSTANCE_LOCK_FILE_NAME))
    }

    fn open_and_try_lock(path: &Path) -> Result<Option<File>, std::io::Error> {
        iris_base::fs_util::create_parent(path)?;
        let file = iris_base::fs_util::retry_sharing_violation(|| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)
        })?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => Err(err),
        }
    }

    /// Path-parameterized non-blocking exclusive lock acquisition (does not touch
    /// process-global state).
    #[cfg(test)]
    pub(crate) fn try_acquire_instance_lock_at(path: &Path) -> InstanceLockOutcome {
        match open_and_try_lock(path) {
            Ok(Some(file)) => InstanceLockOutcome::Acquired(InstanceLockGuard {
                primary_token: None,
                _local_file: Some(file),
            }),
            Ok(None) => InstanceLockOutcome::AlreadyRunning,
            Err(_) => InstanceLockOutcome::Unavailable,
        }
    }

    /// Non-creating probe returning `true` iff `path` exists and is currently locked
    /// by another Iris instance. Never creates files or writes config.
    #[cfg(test)]
    pub(crate) fn is_running_instance_locked_at(path: &Path) -> bool {
        let Ok(file) = OpenOptions::new().read(true).write(true).open(path) else {
            return false;
        };
        matches!(file.try_lock(), Err(TryLockError::WouldBlock))
    }

    pub(super) fn acquire_primary_at(path: &Path) -> InstanceLockOutcome {
        match open_and_try_lock(path) {
            Ok(Some(file)) => {
                let token = PRIMARY_LOCK.install(file);
                InstanceLockOutcome::Acquired(InstanceLockGuard {
                    primary_token: Some(token),
                    #[cfg(test)]
                    _local_file: None,
                })
            }
            Ok(None) => InstanceLockOutcome::AlreadyRunning,
            Err(_) => InstanceLockOutcome::Unavailable,
        }
    }

    /// Only one process may restore or write this profile, in either launch mode.
    pub(crate) fn acquire_primary_instance_lock() -> InstanceLockOutcome {
        let Some(path) = instance_lock_path() else {
            return InstanceLockOutcome::Unavailable;
        };
        acquire_primary_at(&path)
    }

    pub(super) fn release_primary_lockfile() {
        PRIMARY_LOCK.release();
    }
}

#[cfg(any(target_os = "windows", test))]
mod wire {
    use std::io::{self, Read};

    /// Longest Windows path in UTF-16 units (the `\\?\` limit).
    pub(super) const MAX_UNITS: usize = 32_767;
    pub(super) const MAX_PATHS: usize = 16_384;
    pub(super) const MAX_BATCH_UNITS: usize = 1_048_576;

    fn read_length(reader: &mut impl Read) -> io::Result<usize> {
        let mut bytes = [0; 4];
        reader.read_exact(&mut bytes)?;
        Ok(u32::from_le_bytes(bytes) as usize)
    }

    pub(super) fn read_batch<T>(
        reader: &mut impl Read,
        decode: impl Fn(&[u16]) -> T,
    ) -> io::Result<Vec<T>> {
        let count = read_length(reader)?;
        if count > MAX_PATHS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "too many file paths",
            ));
        }
        let mut remaining = MAX_BATCH_UNITS;
        let mut paths = Vec::with_capacity(count);
        for _ in 0..count {
            let units = read_path_units(reader, remaining)?;
            remaining -= units.len();
            paths.push(decode(&units));
        }
        Ok(paths)
    }

    /// Reads a length-prefixed UTF-16LE path payload with strict size and NUL checks.
    fn read_path_units(reader: &mut impl Read, remaining: usize) -> io::Result<Vec<u16>> {
        let len = read_length(reader)?;
        if len == 0 || len > MAX_UNITS.min(remaining) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid file path length",
            ));
        }
        let mut bytes = vec![0u8; len * 2];
        reader.read_exact(&mut bytes)?;
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_le_bytes(*b))
            .collect();
        if units.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "NUL in file path",
            ));
        }
        Ok(units)
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use futures::channel::{mpsc::Sender, oneshot};
    use std::ffi::OsString;
    use std::fs::{File, OpenOptions};
    use std::io::{self, Read, Write};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::{Path, PathBuf};
    use std::ptr::null;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
    use windows_sys::Win32::Foundation::{
        ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_BUSY,
        ERROR_PIPE_CONNECTED, GetLastError,
    };
    use windows_sys::Win32::Storage::FileSystem::{ReadFile, SECURITY_SQOS_PRESENT, WriteFile};
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, DisconnectNamedPipe, GetNamedPipeClientSessionId,
        GetNamedPipeServerProcessId, GetNamedPipeServerSessionId, PIPE_NOWAIT, PIPE_WAIT,
        SetNamedPipeHandleState,
    };
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentProcessId};

    use super::TokenSlot;
    use super::wire::{MAX_BATCH_UNITS, MAX_PATHS, MAX_UNITS, read_batch};

    pub(super) const IO_TIMEOUT: Duration = Duration::from_secs(3);
    const POLL_INTERVAL: Duration = Duration::from_millis(10);
    const ACCEPTED: u8 = 1;
    const REJECTED: u8 = 0;

    pub(crate) struct OpenRequest {
        pub(crate) paths: Vec<PathBuf>,
        pub(crate) ack: oneshot::Sender<()>,
        pub(crate) deadline: Instant,
    }

    struct PipeListener {
        stop: Arc<AtomicBool>,
        done: Arc<AtomicBool>,
        endpoint: String,
        thread: Option<JoinHandle<()>>,
    }

    impl PipeListener {
        /// Stops the background listener and waits until its `FILE_FLAG_FIRST_PIPE_INSTANCE`
        /// handle is closed and the worker thread exits, so a subsequent `relaunch_normal()`
        /// never hits `ERROR_ACCESS_DENIED`.
        fn shutdown(&mut self) {
            self.stop.store(true, Ordering::Release);
            let deadline = Instant::now() + IO_TIMEOUT + Duration::from_millis(500);
            let mut pipe_gone = false;
            while !self.done.load(Ordering::Acquire) {
                if !pipe_gone {
                    match OpenOptions::new()
                        .read(true)
                        .write(true)
                        .custom_flags(SECURITY_SQOS_PRESENT)
                        .open(&self.endpoint)
                    {
                        Ok(conn) => drop(conn),
                        Err(err) if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) => {
                            pipe_gone = true;
                        }
                        Err(_) => {}
                    }
                }
                if self.done.load(Ordering::Acquire) || Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            if self.done.load(Ordering::Acquire)
                && let Some(handle) = self.thread.take()
            {
                let _ = handle.join();
            }
        }
    }

    struct PrimaryWindowsSlot {
        _mutex: OwnedHandle,
        pipe: Option<PipeListener>,
    }

    impl Drop for PrimaryWindowsSlot {
        fn drop(&mut self) {
            // `Drop::drop` runs before struct fields are dropped, so the pipe
            // listener finishes closing its handle before `_mutex` closes.
            if let Some(mut pipe) = self.pipe.take() {
                pipe.shutdown();
            }
        }
    }

    static PRIMARY_WINDOWS_INSTANCE: TokenSlot<PrimaryWindowsSlot> = TokenSlot::new();

    pub(super) fn release_primary_windows_instance() {
        PRIMARY_WINDOWS_INSTANCE.release();
    }

    /// Stops any active Windows single-instance IPC pipe listener while keeping the
    /// primary single-instance mutex held (used when the crash-loop prompt enters Safe Mode).
    pub(crate) fn stop_windows_ipc_listener() {
        let pipe = PRIMARY_WINDOWS_INSTANCE
            .with_value_mut(|held| held.pipe.take())
            .flatten();
        if let Some(mut pipe) = pipe {
            pipe.shutdown();
        }
    }

    /// Holds the per-session mutex for the life of the primary instance.
    pub(crate) struct Guard {
        primary_token: Option<u64>,
    }

    impl Guard {
        fn none() -> Self {
            Self {
                primary_token: None,
            }
        }

        fn register(mutex: OwnedHandle, pipe: Option<PipeListener>) -> Self {
            let token = PRIMARY_WINDOWS_INSTANCE.install(PrimaryWindowsSlot {
                _mutex: mutex,
                pipe,
            });
            Self {
                primary_token: Some(token),
            }
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(token) = self.primary_token.take() {
                PRIMARY_WINDOWS_INSTANCE.release_token(token);
            }
        }
    }

    pub(crate) enum InstanceOutcome {
        /// This process is the primary instance; keep the guard alive.
        Primary(Guard),
        /// The path went to the running normal instance; this process should exit.
        Forwarded,
        /// Safe Mode was requested while another Iris instance already holds the
        /// single-instance mutex. Nothing was forwarded or written; alert and exit.
        SafeModeConflict,
        /// The primary instance could not accept this request.
        Rejected,
    }

    pub(super) fn session_id() -> io::Result<u32> {
        let mut session = 0;
        // SAFETY: plain out-parameter call.
        if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(session)
    }

    fn portable_scope_tag(portable_dir: &Path) -> u64 {
        let canonical = std::fs::canonicalize(portable_dir).unwrap_or_else(|_| portable_dir.into());
        let normalized = canonical.to_string_lossy().to_ascii_lowercase();
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for byte in normalized.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        hash
    }

    pub(super) fn single_instance_names(
        session: u32,
        sid: &str,
        portable_dir: Option<&Path>,
    ) -> (String, String) {
        match portable_dir {
            Some(dir) => {
                let tag = portable_scope_tag(dir);
                (
                    format!(r"Local\Iris.Player.Batch.{sid}.p{tag:016x}"),
                    format!(r"\\.\pipe\iris-open-batch-v2-{session}-{sid}-p{tag:016x}"),
                )
            }
            None => (
                format!(r"Local\Iris.Player.Batch.{sid}"),
                format!(r"\\.\pipe\iris-open-batch-v2-{session}-{sid}"),
            ),
        }
    }

    /// Mode-aware single-instance claim.
    ///
    /// When `safe_mode == true` and another instance already owns the single-instance mutex,
    /// returns [`InstanceOutcome::SafeModeConflict`] immediately without opening the pipe,
    /// forwarding files, or allowing concurrent config writes.
    pub(crate) fn claim_with_mode(
        initial: &[PathBuf],
        opened: Sender<OpenRequest>,
        safe_mode: bool,
    ) -> InstanceOutcome {
        if std::env::var_os("IRIS_SETTINGS").is_some_and(|v| !v.is_empty())
            || std::env::var_os("IRIS_DATA_DIR").is_some_and(|v| !v.is_empty())
        {
            return InstanceOutcome::Primary(Guard::none());
        }
        let (session, sid) = match (session_id(), crate::platform::pipe::current_user_sid()) {
            (Ok(session), Ok(sid)) => (session, sid),
            (Err(e), _) | (_, Err(e)) => {
                log::error!("single instance: {e}");
                return InstanceOutcome::Rejected;
            }
        };
        let portable_dir = iris_base::fs_util::portable_data_dir();
        let (mutex_name, endpoint) = single_instance_names(session, &sid, portable_dir.as_deref());
        claim_named_with_mode(&mutex_name, &endpoint, session, initial, opened, safe_mode)
    }

    pub(super) fn claim_named_with_mode(
        mutex_name: &str,
        endpoint: &str,
        session: u32,
        initial: &[PathBuf],
        opened: Sender<OpenRequest>,
        safe_mode: bool,
    ) -> InstanceOutcome {
        let name: Vec<u16> = mutex_name.encode_utf16().chain(Some(0)).collect();
        // SAFETY: NUL-terminated name; a non-null handle immediately gains an owner.
        let (mutex, exists) = unsafe {
            let handle = CreateMutexW(null(), 0, name.as_ptr());
            if handle.is_null() {
                log::error!("single-instance mutex: {}", io::Error::last_os_error());
                return InstanceOutcome::Rejected;
            }
            let exists = GetLastError() == ERROR_ALREADY_EXISTS;
            (OwnedHandle::from_raw_handle(handle), exists)
        };
        if exists {
            drop(mutex);
            if safe_mode {
                return InstanceOutcome::SafeModeConflict;
            }
            return match forward(endpoint, session, initial) {
                Ok(()) => InstanceOutcome::Forwarded,
                Err(e) => {
                    log::error!("forwarding to the running instance: {e}");
                    InstanceOutcome::Rejected
                }
            };
        }
        if safe_mode {
            // Safe Mode holds the single-instance mutex without starting the file-open
            // IPC pipe listener, keeping its surface minimal and ensuring clean relaunch.
            return InstanceOutcome::Primary(Guard::register(mutex, None));
        }
        let wide: Vec<u16> = endpoint.encode_utf16().chain(Some(0)).collect();
        let pipe = match crate::platform::pipe::create_duplex(&wide, (MAX_UNITS * 2 + 4) as u32) {
            Ok(pipe) => pipe,
            Err(e) => {
                log::error!("file-open pipe: {e}");
                return InstanceOutcome::Rejected;
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_done = Arc::clone(&done);
        let handle = match iris_base::rt::spawn_thread(
            iris_base::rt::ThreadRole::SingleInstanceIpc,
            move || serve(pipe, session, opened, thread_stop, thread_done),
        ) {
            Ok(handle) => handle,
            Err(e) => {
                log::error!("starting file-open listener: {e}");
                return InstanceOutcome::Rejected;
            }
        };
        InstanceOutcome::Primary(Guard::register(
            mutex,
            Some(PipeListener {
                stop,
                done,
                endpoint: endpoint.to_owned(),
                thread: Some(handle),
            }),
        ))
    }

    pub(super) fn forward(endpoint: &str, session: u32, paths: &[PathBuf]) -> io::Result<()> {
        let non_empty: Vec<&PathBuf> = paths.iter().filter(|p| !p.as_os_str().is_empty()).collect();
        if non_empty.len() > MAX_PATHS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "too many file paths",
            ));
        }
        let mut message = (non_empty.len() as u32).to_le_bytes().to_vec();
        let mut remaining = MAX_BATCH_UNITS;
        for path in non_empty {
            let path = std::path::absolute(path)?;
            let start = message.len();
            message.extend_from_slice(&[0; 4]);
            let mut len = 0;
            for unit in path.as_os_str().encode_wide() {
                if len == MAX_UNITS.min(remaining) || unit == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "invalid file path batch",
                    ));
                }
                message.extend_from_slice(&unit.to_le_bytes());
                len += 1;
            }
            message[start..start + 4].copy_from_slice(&(len as u32).to_le_bytes());
            remaining -= len;
        }
        let deadline = Instant::now() + IO_TIMEOUT;
        let pipe = loop {
            match OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(SECURITY_SQOS_PRESENT)
                .open(endpoint)
            {
                Ok(pipe) => break pipe,
                Err(e) if matches!(e.raw_os_error(), Some(code) if code == ERROR_PIPE_BUSY as i32 || code == ERROR_FILE_NOT_FOUND as i32) =>
                {
                    wait_for_io(deadline)?;
                }
                Err(e) => return Err(e),
            }
        };
        let mut server = u32::MAX;
        // SAFETY: valid pipe handle and out-parameter.
        if unsafe { GetNamedPipeServerSessionId(pipe.as_raw_handle(), &mut server) } == 0
            || server != session
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "pipe server is in another session",
            ));
        }
        let mut pid = 0;
        // SAFETY: `pipe` is an open named-pipe client handle and `pid` is a valid out-pointer.
        if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // Windows only honors the grant when this launch is allowed to set focus.
        // SAFETY: `pid` is a plain Win32 process identifier queried from the verified same-session server.
        let _ = unsafe { AllowSetForegroundWindow(pid) };
        set_pipe_mode(&pipe, PIPE_NOWAIT)?;
        let mut io = PipeIo {
            pipe: &pipe,
            deadline,
            stop: None,
        };
        io.write_all(&message)?;
        let mut reply = [0];
        io.read_exact(&mut reply)?;
        // Confirm the read before the server disconnects and discards unread bytes.
        let _ = io.write_all(&reply);
        if reply[0] == ACCEPTED {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                "primary window is closing or unavailable",
            ))
        }
    }

    struct DoneGuard(Arc<AtomicBool>);

    impl Drop for DoneGuard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    fn serve(
        pipe: File,
        session: u32,
        mut opened: Sender<OpenRequest>,
        stop: Arc<AtomicBool>,
        done: Arc<AtomicBool>,
    ) {
        // Declare `_done` before `pipe` so `pipe` drops FIRST (releasing
        // `FILE_FLAG_FIRST_PIPE_INSTANCE`) before `done` flips to `true`, even on unwind.
        let _done = DoneGuard(done);
        let pipe = pipe;
        while !stop.load(Ordering::Acquire) && !opened.is_closed() {
            if let Err(error) = serve_connection_inner(&pipe, session, &mut opened, Some(&stop)) {
                log::error!("file-open pipe listener: {error}");
                break;
            }
        }
    }

    #[cfg(test)]
    pub(super) fn serve_connection(
        pipe: &File,
        session: u32,
        opened: &mut Sender<OpenRequest>,
    ) -> io::Result<()> {
        serve_connection_inner(pipe, session, opened, None)
    }

    fn serve_connection_inner(
        pipe: &File,
        session: u32,
        opened: &mut Sender<OpenRequest>,
        stop: Option<&AtomicBool>,
    ) -> io::Result<()> {
        // The idle accept blocks. Connected reads and writes have a deadline.
        // SAFETY: `pipe` is a live synchronous server pipe handle; null overlapped waits until connect.
        let connected =
            if unsafe { ConnectNamedPipe(pipe.as_raw_handle(), std::ptr::null_mut()) } != 0 {
                true
            } else {
                let error = io::Error::last_os_error();
                match error.raw_os_error().map(|code| code as u32) {
                    Some(ERROR_PIPE_CONNECTED) => true,
                    // A client can open and close before ConnectNamedPipe runs.
                    Some(ERROR_NO_DATA) => false,
                    _ => return Err(error),
                }
            };
        if stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            // SAFETY: `pipe` is a valid owned server pipe handle being torn down.
            let _ = unsafe { DisconnectNamedPipe(pipe.as_raw_handle()) };
            return Ok(());
        }
        if connected
            && let Err(e) = handle_request(pipe, session, opened, stop)
            && !stop.is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            log::warn!("file-open message: {e}");
        }
        // SAFETY: `pipe` is a valid owned server pipe handle ready to disconnect before the next client.
        if unsafe { DisconnectNamedPipe(pipe.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Ok(());
        }
        set_pipe_mode(pipe, PIPE_WAIT)
    }

    fn handle_request(
        pipe: &File,
        session: u32,
        opened: &mut Sender<OpenRequest>,
        stop: Option<&AtomicBool>,
    ) -> io::Result<()> {
        let mut peer_session = u32::MAX;
        // SAFETY: `pipe` is a connected server pipe handle and `peer_session` is a valid out-pointer.
        if unsafe { GetNamedPipeClientSessionId(pipe.as_raw_handle(), &mut peer_session) } == 0
            || peer_session != session
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "pipe client is in another session",
            ));
        }
        set_pipe_mode(pipe, PIPE_NOWAIT)?;
        let deadline = Instant::now() + IO_TIMEOUT;
        let mut io = PipeIo {
            pipe,
            deadline,
            stop,
        };
        let paths = read_batch(&mut io, |units| PathBuf::from(OsString::from_wide(units)))?;
        let (ack, mut acknowledged) = oneshot::channel();
        let accepted = opened
            .try_send(OpenRequest {
                paths,
                ack,
                deadline,
            })
            .is_ok()
            && loop {
                if stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                    break false;
                }
                match acknowledged.try_recv() {
                    Ok(Some(())) => break true,
                    Err(_) => break false,
                    Ok(None) if wait_for_io(deadline).is_err() => break false,
                    Ok(None) => {}
                }
            };
        drop(acknowledged);
        if stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Ok(());
        }
        // Reserve a short response window even if the UI took the whole deadline.
        io.deadline = Instant::now() + Duration::from_millis(100);
        let response = if accepted { ACCEPTED } else { REJECTED };
        io.write_all(&[response])?;
        let mut receipt = [0];
        io.read_exact(&mut receipt)?;
        Ok(())
    }

    fn set_pipe_mode(pipe: &File, mode: u32) -> io::Result<()> {
        // SAFETY: `pipe` is a valid pipe handle and `&mode` points to a live `u32` mode mask.
        if unsafe { SetNamedPipeHandleState(pipe.as_raw_handle(), &mode, null(), null()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn wait_for_io(deadline: Instant) -> io::Result<()> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "file-open pipe timed out",
            ));
        }
        std::thread::sleep(POLL_INTERVAL.min(remaining));
        Ok(())
    }

    struct PipeIo<'a> {
        pipe: &'a File,
        deadline: Instant,
        stop: Option<&'a AtomicBool>,
    }

    impl PipeIo<'_> {
        fn transfer(&self, mut call: impl FnMut(*mut u32) -> i32) -> io::Result<usize> {
            loop {
                if self.stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "file-open pipe listener stopping",
                    ));
                }
                if Instant::now() >= self.deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "file-open pipe timed out",
                    ));
                }
                let mut transferred = 0;
                if call(&mut transferred) != 0 {
                    if transferred != 0 {
                        return Ok(transferred as usize);
                    }
                } else {
                    let e = io::Error::last_os_error();
                    if e.raw_os_error() != Some(ERROR_NO_DATA as i32) {
                        return Err(e);
                    }
                }
                wait_for_io(self.deadline)?;
            }
        }
    }

    impl Read for PipeIo<'_> {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            if bytes.is_empty() {
                return Ok(0);
            }
            // SAFETY: `self.pipe` is a live handle, `bytes` is a valid writable buffer of
            // `bytes.len()` bytes, and `transferred` points to stack storage in `transfer`.
            self.transfer(|transferred| unsafe {
                ReadFile(
                    self.pipe.as_raw_handle(),
                    bytes.as_mut_ptr(),
                    bytes.len() as u32,
                    transferred,
                    std::ptr::null_mut(),
                )
            })
        }
    }

    impl Write for PipeIo<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.is_empty() {
                return Ok(0);
            }
            // SAFETY: `self.pipe` is a live handle, `bytes` is a valid readable slice of
            // `bytes.len()` bytes, and `transferred` points to stack storage in `transfer`.
            self.transfer(|transferred| unsafe {
                WriteFile(
                    self.pipe.as_raw_handle(),
                    bytes.as_ptr(),
                    bytes.len() as u32,
                    transferred,
                    std::ptr::null_mut(),
                )
            })
        }

        fn flush(&mut self) -> io::Result<()> {
            // Writes go straight to the pipe. The receipt synchronizes final delivery.
            Ok(())
        }
    }
}

#[cfg(test)]
use lockfile::{
    INSTANCE_LOCK_FILE_NAME, is_running_instance_locked_at, try_acquire_instance_lock_at,
};
pub(crate) use lockfile::{InstanceLockGuard, InstanceLockOutcome, acquire_primary_instance_lock};

/// Releases any primary single-instance lock held by this process (Windows mutex/pipe
/// and/or advisory lockfile). Call immediately before `platform::relaunch_normal()` when
/// restarting from Safe Mode into normal mode.
pub(crate) fn release_primary_instance_lock() {
    #[cfg(target_os = "windows")]
    imp::release_primary_windows_instance();
    lockfile::release_primary_lockfile();
}

/// Stops any active Windows single-instance IPC pipe listener while keeping the
/// primary single-instance mutex held (no-op on non-Windows platforms).
pub(crate) fn stop_windows_ipc_listener() {
    #[cfg(target_os = "windows")]
    imp::stop_windows_ipc_listener();
}

#[cfg(target_os = "windows")]
pub(crate) use imp::{Guard, InstanceOutcome, OpenRequest, claim_with_mode};

#[cfg(test)]
mod tests {
    use super::wire::{MAX_PATHS, MAX_UNITS, read_batch};
    use std::io::{self, Cursor};

    #[cfg(target_os = "windows")]
    mod win {
        use super::super::imp::*;
        use futures::channel::mpsc::{self, Receiver, TryRecvError};
        use std::io;
        use std::sync::{Mutex, PoisonError, mpsc as sync};
        use std::thread;
        use std::time::{Duration, Instant};

        // Both primary-claim tests share process-global `PRIMARY_WINDOWS_INSTANCE`
        // and the singleton `SingleInstanceIpc` thread cap.
        static PRIMARY_TEST_LOCK: Mutex<()> = Mutex::new(());

        fn request_from(receiver: &mut Receiver<OpenRequest>) -> OpenRequest {
            let deadline = Instant::now() + IO_TIMEOUT;
            loop {
                match receiver.try_recv() {
                    Ok(request) => return request,
                    Err(TryRecvError::Empty) => wait_for_io(deadline).unwrap(),
                    Err(error) => panic!("{error}"),
                }
            }
        }

        #[test]
        fn activation_waits_for_admission_and_unanswered_requests_expire() {
            let session = session_id().unwrap();
            let endpoint = format!(r"\\.\pipe\iris-test-open-{}", std::process::id());
            let wide: Vec<_> = endpoint.encode_utf16().chain(Some(0)).collect();
            let pipe = crate::platform::pipe::create_duplex(&wide, 4096).unwrap();
            let (mut opened, mut receiver) = mpsc::channel(0);
            let server = thread::spawn(move || {
                for _ in 0..2 {
                    serve_connection(&pipe, session, &mut opened).unwrap();
                }
            });

            let (finished, result) = sync::channel();
            let first = endpoint.clone();
            let client =
                thread::spawn(move || finished.send(forward(&first, session, &[])).unwrap());
            let request = request_from(&mut receiver);
            assert!(request.paths.is_empty());
            assert!(matches!(
                result.recv_timeout(Duration::from_millis(30)),
                Err(sync::RecvTimeoutError::Timeout)
            ));
            request.ack.send(()).unwrap();
            result.recv_timeout(IO_TIMEOUT).unwrap().unwrap();
            client.join().unwrap();

            let (finished, result) = sync::channel();
            let client =
                thread::spawn(move || finished.send(forward(&endpoint, session, &[])).unwrap());
            let request = request_from(&mut receiver);
            let error = result
                .recv_timeout(IO_TIMEOUT + Duration::from_secs(1))
                .unwrap()
                .unwrap_err();
            assert!(matches!(
                error.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::ConnectionRefused
            ));
            client.join().unwrap();
            server.join().unwrap();
            assert!(request.ack.send(()).is_err());
        }

        #[test]
        fn safe_mode_claim_returns_conflict_without_forwarding_or_touching_pipe() {
            let _serial = PRIMARY_TEST_LOCK
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let session = session_id().unwrap();
            let pid = std::process::id();
            let mutex_name = format!(r"Local\Iris.Player.TestSafeMode.{pid}");
            let endpoint = format!(r"\\.\pipe\iris-test-safe-mode-{pid}");
            let (tx1, _rx1) = mpsc::channel(1);
            let primary =
                match claim_named_with_mode(&mutex_name, &endpoint, session, &[], tx1, true) {
                    InstanceOutcome::Primary(guard) => guard,
                    _ => panic!("expected first Safe Mode claim to acquire primary mutex"),
                };

            // While primary holds the mutex, a Safe Mode launch MUST return SafeModeConflict
            // without attempting pipe I/O or forwarding paths.
            let (tx2, _rx2) = mpsc::channel(1);
            assert!(matches!(
                claim_named_with_mode(
                    &mutex_name,
                    &endpoint,
                    session,
                    &[std::path::PathBuf::from(r"C:\never-forwarded.mkv")],
                    tx2,
                    true,
                ),
                InstanceOutcome::SafeModeConflict
            ));

            // This fixture owns only the Windows mutex. The file-lock test
            // may be exercising a different profile on another test thread.
            release_primary_windows_instance();
            let (tx3, _rx3) = mpsc::channel(1);
            let reclaimed = claim_named_with_mode(&mutex_name, &endpoint, session, &[], tx3, true);
            assert!(matches!(reclaimed, InstanceOutcome::Primary(_)));
            drop(primary);
            drop(reclaimed);
        }

        #[test]
        fn release_primary_waits_for_busy_pipe_listener_before_reclaim() {
            let _serial = PRIMARY_TEST_LOCK
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let session = session_id().unwrap();
            let pid = std::process::id();
            let mutex_name = format!(r"Local\Iris.Player.TestRelaunchBusy.{pid}");
            let endpoint = format!(r"\\.\pipe\iris-test-relaunch-busy-{pid}");
            let (tx1, mut rx1) = mpsc::channel(1);
            let primary =
                match claim_named_with_mode(&mutex_name, &endpoint, session, &[], tx1, false) {
                    InstanceOutcome::Primary(guard) => guard,
                    _ => panic!("expected primary claim"),
                };

            // Start a client forward whose OpenRequest is intentionally left unacknowledged,
            // holding the listener inside `handle_request`.
            let client_endpoint = endpoint.clone();
            let client = thread::spawn(move || forward(&client_endpoint, session, &[]));
            let _pending_request = request_from(&mut rx1);

            let started = Instant::now();
            release_primary_windows_instance();
            let elapsed = started.elapsed();
            assert!(
                elapsed < Duration::from_secs(1),
                "pipe shutdown should abort busy handle_request swiftly, took {elapsed:?}"
            );

            // Reclaiming immediately (like `relaunch_normal()`) must succeed with no
            // `ERROR_ACCESS_DENIED` on `FILE_FLAG_FIRST_PIPE_INSTANCE`.
            let (tx2, _rx2) = mpsc::channel(1);
            let reclaimed =
                match claim_named_with_mode(&mutex_name, &endpoint, session, &[], tx2, false) {
                    InstanceOutcome::Primary(guard) => guard,
                    _ => panic!("expected immediate primary reclaim after release"),
                };
            let _ = client.join();
            drop(primary);
            drop(reclaimed);
        }
    }

    fn encode_units(units: &[u16]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(4 + units.len() * 2);
        buf.extend_from_slice(&(units.len() as u32).to_le_bytes());
        for &u in units {
            buf.extend_from_slice(&u.to_le_bytes());
        }
        buf
    }

    #[test]
    fn wire_batches_preserve_order_unicode_and_activation() {
        let decode = |units: &[u16]| units.to_vec();
        assert!(
            read_batch(&mut Cursor::new([0; 4]), decode)
                .unwrap()
                .is_empty()
        );
        let names: Vec<Vec<_>> = [r"D:\媒体库\测试 视频.mkv", r"D:\媒体库\中文字幕.srt"]
            .iter()
            .map(|s| s.encode_utf16().collect())
            .collect();
        let mut data = 2u32.to_le_bytes().to_vec();
        for name in &names {
            data.extend(encode_units(name));
        }
        assert_eq!(read_batch(&mut Cursor::new(data), decode).unwrap(), names);
    }

    #[test]
    fn wire_rejects_whole_batch_on_invalid_path_or_count() {
        for invalid in [
            encode_units(&[]),
            encode_units(&[65, 0, 66]),
            ((MAX_UNITS + 1) as u32).to_le_bytes().to_vec(),
            vec![2, 0, 0, 0, 1],
        ] {
            let mut data = 2u32.to_le_bytes().to_vec();
            data.extend(encode_units(&[65]));
            data.extend(invalid);
            assert!(read_batch(&mut Cursor::new(data), |_| ()).is_err());
        }
        let count = ((MAX_PATHS + 1) as u32).to_le_bytes();
        assert_eq!(
            read_batch(&mut Cursor::new(count), |_| ())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn advisory_lockfile_detects_running_instance_and_releases_on_drop() {
        let dir =
            std::env::temp_dir().join(format!("iris-instance-lock-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lock_path = dir.join(super::INSTANCE_LOCK_FILE_NAME);

        assert!(!super::is_running_instance_locked_at(&lock_path));
        assert!(!lock_path.exists());

        let guard1 = match super::try_acquire_instance_lock_at(&lock_path) {
            super::InstanceLockOutcome::Acquired(g) => g,
            other => panic!("expected Acquired, got {other:?}"),
        };
        assert!(super::is_running_instance_locked_at(&lock_path));
        assert!(matches!(
            super::try_acquire_instance_lock_at(&lock_path),
            super::InstanceLockOutcome::AlreadyRunning
        ));

        drop(guard1);
        assert!(!super::is_running_instance_locked_at(&lock_path));

        let guard2 = match super::try_acquire_instance_lock_at(&lock_path) {
            super::InstanceLockOutcome::Acquired(g) => g,
            other => panic!("expected re-Acquired after drop, got {other:?}"),
        };
        drop(guard2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn primary_lockfile_release_allows_immediate_reacquisition_for_relaunch() {
        let dir = std::env::temp_dir().join(format!(
            "iris-instance-relaunch-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let lock_path = dir.join(super::INSTANCE_LOCK_FILE_NAME);

        let guard1 = match super::lockfile::acquire_primary_at(&lock_path) {
            super::InstanceLockOutcome::Acquired(g) => g,
            other => panic!("expected Acquired, got {other:?}"),
        };
        assert!(matches!(
            super::try_acquire_instance_lock_at(&lock_path),
            super::InstanceLockOutcome::AlreadyRunning
        ));

        // Release only this fixture's lock, while guard1 is still alive.
        // The concurrent Windows relaunch test owns the named mutex.
        super::lockfile::release_primary_lockfile();
        let guard2 = match super::lockfile::acquire_primary_at(&lock_path) {
            super::InstanceLockOutcome::Acquired(g) => g,
            other => panic!("expected immediate re-acquire after release, got {other:?}"),
        };

        // Dropping the old `guard1` MUST NOT release `guard2`'s newer lock.
        drop(guard1);
        assert!(super::is_running_instance_locked_at(&lock_path));
        assert!(matches!(
            super::try_acquire_instance_lock_at(&lock_path),
            super::InstanceLockOutcome::AlreadyRunning
        ));

        drop(guard2);
        assert!(!super::is_running_instance_locked_at(&lock_path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn portable_windows_single_instance_names_isolate_from_installed_and_other_portable_copies() {
        let (std_mutex, std_pipe) = super::imp::single_instance_names(1, "S-1-5-21-1", None);
        let (usb_a_mutex, usb_a_pipe) = super::imp::single_instance_names(
            1,
            "S-1-5-21-1",
            Some(std::path::Path::new(r"E:\Iris\portable_data")),
        );
        let (usb_a_case_mutex, usb_a_case_pipe) = super::imp::single_instance_names(
            1,
            "S-1-5-21-1",
            Some(std::path::Path::new(r"e:\iris\PORTABLE_DATA")),
        );
        let (usb_b_mutex, usb_b_pipe) = super::imp::single_instance_names(
            1,
            "S-1-5-21-1",
            Some(std::path::Path::new(r"F:\Iris\portable_data")),
        );

        assert_ne!(std_mutex, usb_a_mutex);
        assert_ne!(std_pipe, usb_a_pipe);
        assert_eq!(usb_a_mutex, usb_a_case_mutex);
        assert_eq!(usb_a_pipe, usb_a_case_pipe);
        assert_ne!(usb_a_mutex, usb_b_mutex);
        assert_ne!(usb_a_pipe, usb_b_pipe);
    }
}
