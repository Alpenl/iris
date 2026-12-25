//! Unified cancellation tokens, monotonic deadlines, and the workspace-wide OS
//! thread inventory and budget registry.
//!
//! All production OS threads across `iris-core` and `iris` must be spawned via
//! [`spawn_thread`] or [`spawn_thread_named`] with a registered [`ThreadRole`].
//! `scripts/check-project.py` forbids raw `std::thread::spawn` and unregistered
//! `std::thread::Builder` calls in production code; every role's canonical name
//! and budget must also be recorded in `docs/ARCHITECTURE.md` §6.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::net::{Shutdown, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use mio::Waker;

/// Centralized concurrency and OS thread caps shared across network, playback,
/// plugin runtime, and application services.
pub mod budget {
    pub const CONTROL_PIPE_THREADS: usize = 1;
    pub const SINGLE_INSTANCE_THREADS: usize = 1;
    pub const APP_UPDATER_THREADS: usize = 1;
    pub const PLUGIN_UPDATER_THREADS_PER_HANDLE: usize = 1;
    pub const VIDEO_SURFACE_THREADS_PER_VIEWPORT: usize = 1;
    pub const MPV_EVENT_PUMP_THREADS_PER_SESSION: usize = 1;
    pub const HLS_PROBE_WORKERS_GLOBAL: usize = 16;
    pub const VIDEO_PREVIEW_WORKER_THREADS_PER_SERVICE: usize = 1;

    pub const MEDIA_RELAY_LISTENERS_GLOBAL: usize = 8;
    pub const MEDIA_RELAY_REAPERS_GLOBAL: usize = 8;
    pub const MEDIA_RELAY_WORKERS_PER_RELAY: usize = 8;
    pub const MEDIA_RELAY_WORKERS_GLOBAL: usize = 32;

    pub const SYSTEM_DNS_ACTIVE_LOOKUPS: usize = 16;
    pub const SYSTEM_DNS_WORKERS_GLOBAL: usize = 64;

    pub const WASM_EPOCH_THREADS_PER_ENGINE: usize = 1;
    pub const ARTIFACT_CLEANUP_THREADS_PER_HOST: usize = 1;
    pub const PLUGIN_COORDINATOR_THREADS_PER_HUB: usize = 1;

    pub const PLUGIN_CONTROL_STORES_PER_PLUGIN: u64 = 1;
    pub const PLUGIN_CONTROL_STORES_GLOBAL: u64 = 64;
    pub const PLUGIN_STREAM_STORES_PER_PLUGIN: u64 = 2;
    pub const PLUGIN_STREAM_STORES_GLOBAL: u64 = 8;

    pub const PLUGIN_CONTROL_IO_WORKERS: usize = 4;
    pub const PLUGIN_STREAM_IO_WORKERS: usize = 8;
    pub const PLUGIN_PACKAGE_IO_WORKERS: usize = 2;
    pub const PLUGIN_SETUP_IO_WORKERS: usize = 2;

    pub const PLUGIN_AUTH_CALLBACKS_PER_PLUGIN: u64 = 1;
    pub const PLUGIN_AUTH_CALLBACKS_GLOBAL: u64 = 4;
    pub const PLUGIN_ORIGIN_DNS_PER_PLUGIN: u64 = 6;
    pub const PLUGIN_ORIGIN_DNS_GLOBAL: u64 = 16;
    pub const PLUGIN_SOCKET_PUMPS_PER_KIND_PLUGIN: u64 = 4;
    pub const PLUGIN_SOCKET_PUMPS_PER_KIND_GLOBAL: u64 = 16;
    pub const PLUGIN_RELAY_LISTENERS_PER_PLUGIN: u64 = 4;
    pub const PLUGIN_RELAY_LISTENERS_GLOBAL: u64 = 12;
    pub const PLUGIN_RELAY_WORKERS_PER_RELAY: usize = 8;
    pub const PLUGIN_RELAY_WORKERS_GLOBAL: u64 = 32;
}

/// Reason a cancellable or deadline-bounded wait terminated early.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitError {
    Cancelled,
    TimedOut,
}

impl fmt::Display for WaitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("operation cancelled"),
            Self::TimedOut => f.write_str("operation deadline exceeded"),
        }
    }
}

impl std::error::Error for WaitError {}

/// Monotonic wall-clock deadline shared across blocking I/O, condition-variable
/// waits, `mio::Poll` loops, and Wasm host call checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Deadline(Instant);

impl Deadline {
    pub const fn at(instant: Instant) -> Self {
        Self(instant)
    }

    pub fn after(duration: Duration) -> Self {
        Self(Instant::now() + duration)
    }

    pub fn from_optional(instant: Option<Instant>) -> Option<Self> {
        instant.map(Self)
    }

    pub const fn instant(self) -> Instant {
        self.0
    }

    pub fn min(self, other: Self) -> Self {
        if self.0 <= other.0 { self } else { other }
    }

    pub fn min_duration(self, cap: Duration) -> Self {
        self.min(Self::after(cap))
    }

    pub fn is_expired(self) -> bool {
        Instant::now() >= self.0
    }

    pub fn remaining(self) -> std::result::Result<Duration, WaitError> {
        self.0
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(WaitError::TimedOut)
    }

    pub fn remaining_capped(self, cap: Duration) -> std::result::Result<Duration, WaitError> {
        self.remaining().map(|d| d.min(cap))
    }
}

/// Hierarchical, lock-free-polled cancellation token that interrupts blocked
/// TCP sockets, `mio::Poll` loops, `Condvar` waiters, and child scopes.
#[derive(Default, Clone)]
pub struct CancelToken(Arc<CancelInner>);

impl fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

#[derive(Default)]
struct CancelInner {
    cancelled: AtomicBool,
    state: Mutex<CancelState>,
}

#[derive(Default)]
struct CancelState {
    next_id: u64,
    sockets: BTreeMap<u64, TcpStream>,
    connects: BTreeMap<u64, Arc<Waker>>,
    callbacks: BTreeMap<u64, Arc<dyn Fn() + Send + Sync>>,
    children: Vec<Weak<CancelInner>>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Lock-free check suitable for tight I/O loops and Wasm host-import gates.
    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }

    /// True for clones of the same token, but not for linked child tokens.
    pub fn same_token(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Link `child` so cancelling `self` also cancels `child` without transferring ownership.
    pub fn link(&self, child: &Self) -> Result<()> {
        if self.same_token(child) {
            return Ok(());
        }
        let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_cancelled() {
            drop(state);
            child.cancel();
            bail!(WaitError::Cancelled);
        }
        state.children.retain(|w| w.strong_count() > 0);
        let weak = Arc::downgrade(&child.0);
        if !state.children.iter().any(|w| w.ptr_eq(&weak)) {
            state.children.push(weak);
        }
        Ok(())
    }

    /// Transitions the token to cancelled, shutting down registered sockets and
    /// running wakeups outside the internal lock. Returns `true` on first cancel.
    pub fn cancel(&self) -> bool {
        if self.is_cancelled() {
            return false;
        }
        let (sockets, connects, callbacks, children) = {
            let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
            if self.0.cancelled.swap(true, Ordering::AcqRel) {
                return false;
            }
            (
                std::mem::take(&mut state.sockets),
                std::mem::take(&mut state.connects),
                std::mem::take(&mut state.callbacks),
                std::mem::take(&mut state.children),
            )
        };
        for socket in sockets.into_values() {
            let _ = socket.shutdown(Shutdown::Both);
        }
        for wake in connects.into_values() {
            let _ = wake.wake();
        }
        let mut first_panic = None;
        for wake in callbacks.into_values() {
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| wake()))
                && first_panic.is_none()
            {
                first_panic = Some(payload);
            }
        }
        for child in children {
            if let Some(arc) = child.upgrade()
                && let Err(payload) = catch_unwind(AssertUnwindSafe(|| Self(arc).cancel()))
                && first_panic.is_none()
            {
                first_panic = Some(payload);
            }
        }
        if let Some(payload) = first_panic {
            resume_unwind(payload);
        }
        true
    }

    pub fn child(&self) -> Result<Self> {
        let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_cancelled() {
            bail!(WaitError::Cancelled);
        }
        state.children.retain(|w| w.strong_count() > 0);
        let child = Self::new();
        state.children.push(Arc::downgrade(&child.0));
        Ok(child)
    }

    /// Checks cancellation and an optional [`Deadline`] in one step.
    pub fn check(
        &self,
        deadline: Option<Deadline>,
    ) -> std::result::Result<Option<Duration>, WaitError> {
        if self.is_cancelled() {
            return Err(WaitError::Cancelled);
        }
        deadline.map(Deadline::remaining).transpose()
    }

    /// Computes the remaining timeout bounded by `limit`, failing immediately on
    /// cancellation or an expired [`Deadline`].
    pub fn remaining_timeout(
        &self,
        deadline: Option<Deadline>,
        limit: Duration,
    ) -> std::result::Result<Duration, WaitError> {
        if self.is_cancelled() {
            return Err(WaitError::Cancelled);
        }
        match deadline {
            Some(d) => d.remaining_capped(limit),
            None => {
                if limit.is_zero() {
                    Err(WaitError::TimedOut)
                } else {
                    Ok(limit)
                }
            }
        }
    }

    pub fn register(&self, socket: &TcpStream) -> Result<SocketRegistration> {
        if self.is_cancelled() {
            bail!(WaitError::Cancelled);
        }
        let cloned = socket.try_clone()?;
        let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_cancelled() {
            bail!(WaitError::Cancelled);
        }
        state.next_id += 1;
        let id = state.next_id;
        state.sockets.insert(id, cloned);
        Ok(SocketRegistration(self.clone(), id))
    }

    pub fn register_connect(&self, wake: Waker) -> Result<ConnectRegistration> {
        self.register_shared_wake(Arc::new(wake))
    }

    pub fn register_shared_wake(&self, wake: Arc<Waker>) -> Result<ConnectRegistration> {
        let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_cancelled() {
            bail!(WaitError::Cancelled);
        }
        state.next_id += 1;
        let id = state.next_id;
        state.connects.insert(id, wake);
        Ok(ConnectRegistration(self.clone(), id))
    }

    /// Registers a wakeup callback invoked after `CancelState`'s lock is released
    /// when [`Self::cancel`] runs. Fails immediately if already cancelled.
    pub fn register_callback(
        &self,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<CancelCallbackRegistration> {
        let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_cancelled() {
            bail!(WaitError::Cancelled);
        }
        state.next_id += 1;
        let id = state.next_id;
        state.callbacks.insert(id, wake);
        Ok(CancelCallbackRegistration(self.clone(), id))
    }

    /// Sleeps until `target` unless cancelled first, waking immediately on [`Self::cancel`].
    pub fn sleep_until(&self, target: Deadline) -> std::result::Result<(), WaitError> {
        if self.is_cancelled() {
            return Err(WaitError::Cancelled);
        }
        if target.remaining().is_err() {
            return Ok(());
        }
        let pair = Arc::new((Mutex::new(false), Condvar::new()));
        let wake_pair = Arc::clone(&pair);
        let Ok(_reg) = self.register_callback(Arc::new(move || {
            let (lock, cv) = &*wake_pair;
            *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
            cv.notify_all();
        })) else {
            return Err(WaitError::Cancelled);
        };
        let (lock, cv) = &*pair;
        let mut cancelled = lock.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if *cancelled || self.is_cancelled() {
                return Err(WaitError::Cancelled);
            }
            let Ok(remaining) = target.remaining() else {
                return Ok(());
            };
            let (guard, _) = cv
                .wait_timeout(cancelled, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            cancelled = guard;
        }
    }
}

/// Overflow-checked monotonic `u64` identifier counter shared across runtime subsystems.
#[derive(Debug)]
pub struct CheckedIdCounter(AtomicU64);

impl CheckedIdCounter {
    pub const fn new(start: u64) -> Self {
        Self(AtomicU64::new(start))
    }

    /// Allocates the next monotonic identifier, returning `None` if exhausted.
    pub fn next(&self) -> Option<u64> {
        self.0
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .ok()
    }
}

/// Bounded retry configuration enforced against one shared wall-clock [`Deadline`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub timeout: Duration,
    pub backoff: Duration,
}

/// Failure returned by [`retry_with_deadline`].
#[derive(Debug, PartialEq, Eq)]
pub enum RetryError<E> {
    Cancelled,
    Failed { error: E, attempt: u32 },
}

/// Runs `op` up to `policy.max_attempts` times within a single [`Deadline`], sleeping
/// `policy.backoff` with immediate cancellation between retryable failures. Never retries
/// once `Instant::now() + policy.backoff >= deadline`.
pub fn retry_with_deadline<T, E>(
    cancel: &CancelToken,
    policy: RetryPolicy,
    mut op: impl FnMut(u32, Deadline) -> std::result::Result<T, E>,
    mut is_retryable: impl FnMut(&E) -> bool,
) -> std::result::Result<T, RetryError<E>> {
    let deadline = Deadline::after(policy.timeout);
    let max_attempts = policy.max_attempts.max(1);
    let mut attempt = 1u32;
    loop {
        if cancel.is_cancelled() {
            return Err(RetryError::Cancelled);
        }
        let err = match op(attempt, deadline) {
            Ok(value) => return Ok(value),
            Err(err) => err,
        };
        if cancel.is_cancelled() {
            return Err(RetryError::Cancelled);
        }
        let backoff_until = Deadline::after(policy.backoff);
        if !is_retryable(&err) || attempt >= max_attempts || backoff_until >= deadline {
            return Err(RetryError::Failed {
                error: err,
                attempt,
            });
        }
        if cancel.sleep_until(backoff_until).is_err() {
            return Err(RetryError::Cancelled);
        }
        attempt += 1;
    }
}

pub struct SocketRegistration(CancelToken, u64);

impl Drop for SocketRegistration {
    fn drop(&mut self) {
        if !self.0.is_cancelled() {
            self.0
                .0
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .sockets
                .remove(&self.1);
        }
    }
}

pub struct ConnectRegistration(CancelToken, u64);

impl Drop for ConnectRegistration {
    fn drop(&mut self) {
        if !self.0.is_cancelled() {
            self.0
                .0
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .connects
                .remove(&self.1);
        }
    }
}

pub struct CancelCallbackRegistration(CancelToken, u64);

impl Drop for CancelCallbackRegistration {
    fn drop(&mut self) {
        if !self.0.is_cancelled() {
            self.0
                .0
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .callbacks
                .remove(&self.1);
        }
    }
}

/// Complete enumeration of OS thread roles permitted in production builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(usize)]
pub enum ThreadRole {
    ControlPipe = 0,
    SingleInstanceIpc = 1,
    VideoSurface = 2,
    MpvEventPump = 3,
    MediaRelayListener = 4,
    MediaRelayReaper = 5,
    MediaRelayWorker = 6,
    SystemDnsWorker = 7,
    WasmEpochTimer = 8,
    ArtifactCleanup = 9,
    PluginCoordinator = 10,
    PluginStoreActor = 11,
    PluginPoolWorker = 12,
    PluginAuthCallback = 13,
    PluginOriginDns = 14,
    PluginSocketPump = 15,
    PluginRelayListener = 16,
    PluginRelayWorker = 17,
    AppUpdater = 18,
    PluginUpdater = 19,
    HlsProbeWorker = 20,
    VideoPreviewWorker = 21,
}

impl ThreadRole {
    pub const COUNT: usize = 22;

    pub const ALL: [Self; Self::COUNT] = [
        Self::ControlPipe,
        Self::SingleInstanceIpc,
        Self::VideoSurface,
        Self::MpvEventPump,
        Self::MediaRelayListener,
        Self::MediaRelayReaper,
        Self::MediaRelayWorker,
        Self::SystemDnsWorker,
        Self::WasmEpochTimer,
        Self::ArtifactCleanup,
        Self::PluginCoordinator,
        Self::PluginStoreActor,
        Self::PluginPoolWorker,
        Self::PluginAuthCallback,
        Self::PluginOriginDns,
        Self::PluginSocketPump,
        Self::PluginRelayListener,
        Self::PluginRelayWorker,
        Self::AppUpdater,
        Self::PluginUpdater,
        Self::HlsProbeWorker,
        Self::VideoPreviewWorker,
    ];

    /// Canonical OS thread name (or prefix for suffixed actor/pool roles).
    pub const fn base_name(self) -> &'static str {
        match self {
            Self::ControlPipe => "iris-control",
            Self::SingleInstanceIpc => "iris-open-files",
            Self::VideoSurface => "iris-video",
            Self::MpvEventPump => "iris-mpv-events",
            Self::MediaRelayListener => "iris-media-relay",
            Self::MediaRelayReaper => "iris-relay-reap",
            Self::MediaRelayWorker => "iris-media-request",
            Self::SystemDnsWorker => "iris-http-dns",
            Self::WasmEpochTimer => "iris-wasm-epoch",
            Self::ArtifactCleanup => "iris-artifact-cleanup",
            Self::PluginCoordinator => "iris-plugin-coordinator",
            Self::PluginStoreActor => "iris-plugin-",
            Self::PluginPoolWorker => "iris-plugin-",
            Self::PluginAuthCallback => "iris-plugin-auth",
            Self::PluginOriginDns => "iris-origin-dns",
            Self::PluginSocketPump => "iris-plugin-socket",
            Self::PluginRelayListener => "iris-plugin-relay",
            Self::PluginRelayWorker => "iris-plugin-range",
            Self::AppUpdater => "iris-updater",
            Self::PluginUpdater => "iris-plugin-updater",
            Self::HlsProbeWorker => "iris-hls-probe",
            Self::VideoPreviewWorker => "iris-video-preview",
        }
    }

    /// Process-global thread cap enforced directly at spawn time for singleton
    /// and unscoped roles. Subsystem/Ledger-admitted roles return `None` here
    /// because their owning pool or `Ledger` enforces [`budget`] before spawn.
    const fn process_cap(self) -> Option<usize> {
        match self {
            Self::ControlPipe => Some(budget::CONTROL_PIPE_THREADS),
            Self::SingleInstanceIpc => Some(budget::SINGLE_INSTANCE_THREADS),
            Self::AppUpdater => Some(budget::APP_UPDATER_THREADS),
            Self::HlsProbeWorker => Some(budget::HLS_PROBE_WORKERS_GLOBAL),
            Self::VideoSurface
            | Self::MpvEventPump
            | Self::VideoPreviewWorker
            | Self::MediaRelayListener
            | Self::MediaRelayReaper
            | Self::MediaRelayWorker
            | Self::SystemDnsWorker
            | Self::WasmEpochTimer
            | Self::ArtifactCleanup
            | Self::PluginCoordinator
            | Self::PluginStoreActor
            | Self::PluginPoolWorker
            | Self::PluginAuthCallback
            | Self::PluginOriginDns
            | Self::PluginSocketPump
            | Self::PluginRelayListener
            | Self::PluginRelayWorker
            | Self::PluginUpdater => None,
        }
    }
}

static LIVE_THREADS: [AtomicUsize; ThreadRole::COUNT] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];

struct ThreadLease(ThreadRole);

impl ThreadLease {
    fn acquire(role: ThreadRole) -> io::Result<Self> {
        let slot = &LIVE_THREADS[role as usize];
        if let Some(cap) = role.process_cap() {
            slot.try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < cap).then_some(n + 1)
            })
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!("thread budget exceeded for {}", role.base_name()),
                )
            })?;
        } else {
            slot.fetch_add(1, Ordering::AcqRel);
        }
        Ok(Self(role))
    }
}

impl Drop for ThreadLease {
    fn drop(&mut self) {
        LIVE_THREADS[self.0 as usize].fetch_sub(1, Ordering::AcqRel);
    }
}

/// Current number of live OS threads running under `role`.
pub fn live_threads(role: ThreadRole) -> usize {
    LIVE_THREADS[role as usize].load(Ordering::Acquire)
}

/// Spawns a registered OS thread with its canonical [`ThreadRole::base_name`].
pub fn spawn_thread<F, T>(role: ThreadRole, f: F) -> io::Result<JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    spawn_with_full_name(role, role.base_name().to_owned(), f)
}

/// Spawns a registered OS thread with a dynamic suffix appended to [`ThreadRole::base_name`].
pub fn spawn_thread_named<F, T>(role: ThreadRole, suffix: &str, f: F) -> io::Result<JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let mut name = String::with_capacity(role.base_name().len() + suffix.len());
    name.push_str(role.base_name());
    name.push_str(suffix);
    spawn_with_full_name(role, name, f)
}

fn spawn_with_full_name<F, T>(role: ThreadRole, name: String, f: F) -> io::Result<JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let lease = ThreadLease::acquire(role)?;
    thread::Builder::new().name(name).spawn(move || {
        let _lease = lease;
        f()
    })
}

#[cfg(test)]
mod tests {
    use super::{CancelToken, Deadline, ThreadRole, WaitError, live_threads, spawn_thread};
    use std::io;
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    #[test]
    fn cancel_token_propagates_to_children_and_deadline_enforces_timeouts() {
        let root = CancelToken::new();
        let child = root.child().unwrap();
        let linked = CancelToken::new();
        root.link(&linked).unwrap();

        let future = Deadline::after(Duration::from_secs(5));
        assert!(
            root.remaining_timeout(Some(future), Duration::from_secs(1))
                .unwrap()
                <= Duration::from_secs(1)
        );

        let expired = Deadline::after(Duration::ZERO);
        assert_eq!(root.check(Some(expired)), Err(WaitError::TimedOut));

        assert!(root.cancel());
        assert!(!root.cancel());
        assert!(child.is_cancelled());
        assert!(linked.is_cancelled());
        assert_eq!(root.check(Some(future)), Err(WaitError::Cancelled));
        assert!(root.child().is_err());
    }

    #[test]
    fn cancellation_drains_callbacks_and_children_before_rethrowing_callback_panic() {
        let root = CancelToken::new();
        let child = root.child().unwrap();
        let callback_ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let callback_ran_clone = callback_ran.clone();
        let _panic_reg = root
            .register_callback(Arc::new(|| panic!("callback fixture")))
            .unwrap();
        let _normal_reg = root
            .register_callback(Arc::new(move || {
                callback_ran_clone.store(true, std::sync::atomic::Ordering::Release);
            }))
            .unwrap();

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| root.cancel()));
        assert!(result.is_err());
        assert!(callback_ran.load(std::sync::atomic::Ordering::Acquire));
        assert!(child.is_cancelled());
    }

    #[test]
    fn thread_registry_tracks_live_threads_and_enforces_singleton_caps() {
        let barrier = Arc::new(Barrier::new(2));
        let worker_barrier = barrier.clone();
        let handle = spawn_thread(ThreadRole::ControlPipe, move || {
            worker_barrier.wait();
            worker_barrier.wait();
        })
        .unwrap();

        barrier.wait();
        assert_eq!(live_threads(ThreadRole::ControlPipe), 1);

        let second = spawn_thread(ThreadRole::ControlPipe, || {});
        assert_eq!(second.unwrap_err().kind(), io::ErrorKind::WouldBlock);

        barrier.wait();
        handle.join().unwrap();
        assert_eq!(live_threads(ThreadRole::ControlPipe), 0);
    }

    #[test]
    fn checked_id_counter_increments_and_stops_at_max() {
        let counter = super::CheckedIdCounter::new(1);
        assert_eq!(counter.next(), Some(1));
        assert_eq!(counter.next(), Some(2));

        let saturated = super::CheckedIdCounter::new(u64::MAX - 1);
        assert_eq!(saturated.next(), Some(u64::MAX - 1));
        assert_eq!(saturated.next(), None);
        assert_eq!(saturated.next(), None);
    }

    #[test]
    fn retry_with_deadline_respects_retryability_deadline_and_immediate_cancel() {
        use super::{RetryError, RetryPolicy, retry_with_deadline};
        use std::time::Instant;

        // 1. Retries transient failure within budget and keeps one shared deadline.
        let mut seen_deadlines = Vec::new();
        let value = retry_with_deadline(
            &CancelToken::new(),
            RetryPolicy {
                max_attempts: 3,
                timeout: Duration::from_secs(5),
                backoff: Duration::from_millis(5),
            },
            |attempt, deadline| {
                seen_deadlines.push(deadline);
                if attempt < 2 {
                    Err("transient")
                } else {
                    Ok(42)
                }
            },
            |err| *err == "transient",
        )
        .unwrap();
        assert_eq!(value, 42);
        assert_eq!(seen_deadlines.len(), 2);
        assert_eq!(seen_deadlines[0], seen_deadlines[1]);

        // 2. Non-retryable error fails immediately on attempt 1.
        let mut calls = 0u32;
        let err = retry_with_deadline(
            &CancelToken::new(),
            RetryPolicy {
                max_attempts: 4,
                timeout: Duration::from_secs(5),
                backoff: Duration::from_millis(50),
            },
            |_, _| -> Result<(), &'static str> {
                calls += 1;
                Err("fatal")
            },
            |err| *err == "transient",
        )
        .unwrap_err();
        assert_eq!(calls, 1);
        assert_eq!(
            err,
            RetryError::Failed {
                error: "fatal",
                attempt: 1
            }
        );

        // 3. Never sleeps or retries when backoff_until >= deadline.
        let started = Instant::now();
        let mut attempts = 0u32;
        let err = retry_with_deadline(
            &CancelToken::new(),
            RetryPolicy {
                max_attempts: 5,
                timeout: Duration::from_millis(20),
                backoff: Duration::from_millis(500),
            },
            |_, _| -> Result<(), &'static str> {
                attempts += 1;
                Err("transient")
            },
            |_| true,
        )
        .unwrap_err();
        assert_eq!(attempts, 1);
        assert!(started.elapsed() < Duration::from_millis(250));
        assert_eq!(
            err,
            RetryError::Failed {
                error: "transient",
                attempt: 1
            }
        );

        // 4. Cancellation wakes backoff sleep promptly without waiting for full backoff.
        let cancel = CancelToken::new();
        let cancel_bg = cancel.clone();
        let started = Instant::now();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            cancel_bg.cancel();
        });
        let err = retry_with_deadline(
            &cancel,
            RetryPolicy {
                max_attempts: 3,
                timeout: Duration::from_secs(10),
                backoff: Duration::from_secs(5),
            },
            |_, _| -> Result<(), &'static str> { Err("transient") },
            |_| true,
        )
        .unwrap_err();
        canceller.join().unwrap();
        assert_eq!(err, RetryError::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
