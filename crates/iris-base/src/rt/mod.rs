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
    pub const SINGLE_INSTANCE_THREADS: usize = 1;
    pub const APP_UPDATER_THREADS: usize = 1;
    pub const HLS_PROBE_WORKERS_GLOBAL: usize = 16;

    pub const MEDIA_RELAY_LISTENERS_GLOBAL: usize = 8;
    pub const MEDIA_RELAY_REAPERS_GLOBAL: usize = 8;
    pub const MEDIA_RELAY_WORKERS_PER_RELAY: usize = 8;
    pub const MEDIA_RELAY_WORKERS_GLOBAL: usize = 32;

    pub const SYSTEM_DNS_ACTIVE_LOOKUPS: usize = 16;
    pub const SYSTEM_DNS_WORKERS_GLOBAL: usize = 64;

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
        f.write_str(match self {
            Self::Cancelled => "operation cancelled",
            Self::TimedOut => "operation deadline exceeded",
        })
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
        Self(saturating_instant_add(Instant::now(), duration))
    }
    pub fn from_optional(instant: Option<Instant>) -> Option<Self> {
        instant.map(Self)
    }
    pub const fn instant(self) -> Instant {
        self.0
    }
    pub fn min(self, other: Self) -> Self {
        Self(self.0.min(other.0))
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

fn saturating_instant_add(now: Instant, duration: Duration) -> Instant {
    if let Some(target) = now.checked_add(duration) {
        return target;
    }
    let (mut lo, mut hi) = (0u64, u64::MAX);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if now.checked_add(Duration::from_secs(mid)).is_some() {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    now.checked_add(Duration::from_secs(lo)).unwrap_or(now)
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

    fn lock(&self) -> std::sync::MutexGuard<'_, CancelState> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn register_entry<R>(&self, insert: impl FnOnce(&mut CancelState, u64) -> R) -> Result<R> {
        let mut state = self.lock();
        if self.is_cancelled() {
            bail!(WaitError::Cancelled);
        }
        state.next_id = state
            .next_id
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("cancel registration ID exhausted"))?;
        let id = state.next_id;
        Ok(insert(&mut state, id))
    }

    /// Link `child` so cancelling `self` also cancels `child` without transferring ownership.
    pub fn link(&self, child: &Self) -> Result<()> {
        if self.same_token(child) {
            return Ok(());
        }
        let mut state = self.lock();
        if self.is_cancelled() {
            drop(state);
            child.cancel();
            bail!(WaitError::Cancelled);
        }
        state.children.retain(|w| {
            w.upgrade()
                .is_some_and(|c| !c.cancelled.load(Ordering::Acquire))
        });
        if child.is_cancelled() {
            return Ok(());
        }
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
            let mut state = self.lock();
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
        let mut run = |f: &mut dyn FnMut()| {
            if let Err(payload) = catch_unwind(AssertUnwindSafe(f))
                && first_panic.is_none()
            {
                first_panic = Some(payload);
            }
        };
        for wake in callbacks.into_values() {
            run(&mut || wake());
        }
        for child in children {
            if let Some(arc) = child.upgrade() {
                run(&mut || _ = Self(Arc::clone(&arc)).cancel());
            }
        }
        if let Some(payload) = first_panic {
            resume_unwind(payload);
        }
        true
    }

    pub fn child(&self) -> Result<Self> {
        let child = Self::new();
        self.link(&child).map(|()| child)
    }
    pub fn check(
        &self,
        deadline: Option<Deadline>,
    ) -> std::result::Result<Option<Duration>, WaitError> {
        (!self.is_cancelled())
            .then_some(())
            .ok_or(WaitError::Cancelled)
            .and_then(|()| deadline.map(Deadline::remaining).transpose())
    }
    /// Computes the remaining timeout bounded by `limit`, failing immediately on
    /// cancellation or an expired [`Deadline`].
    pub fn remaining_timeout(
        &self,
        deadline: Option<Deadline>,
        limit: Duration,
    ) -> std::result::Result<Duration, WaitError> {
        match self.check(deadline)? {
            Some(rem) => Ok(rem.min(limit)),
            None if limit.is_zero() => Err(WaitError::TimedOut),
            None => Ok(limit),
        }
    }
    pub fn register(&self, socket: &TcpStream) -> Result<SocketRegistration> {
        if self.is_cancelled() {
            bail!(WaitError::Cancelled);
        }
        let cloned = socket.try_clone()?;
        self.register_entry(|s, id| {
            s.sockets.insert(id, cloned);
            SocketRegistration(self.clone(), id)
        })
    }
    pub fn register_connect(&self, wake: Waker) -> Result<ConnectRegistration> {
        self.register_shared_wake(Arc::new(wake))
    }
    pub fn register_shared_wake(&self, wake: Arc<Waker>) -> Result<ConnectRegistration> {
        self.register_entry(|s, id| {
            s.connects.insert(id, wake);
            ConnectRegistration(self.clone(), id)
        })
    }
    /// Registers a wakeup callback invoked after `CancelState`'s lock is released.
    pub fn register_callback(
        &self,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<CancelCallbackRegistration> {
        self.register_entry(|s, id| {
            s.callbacks.insert(id, wake);
            CancelCallbackRegistration(self.clone(), id)
        })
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
                .wait_timeout(cancelled, remaining.min(Duration::from_secs(3600)))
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
        let error = match op(attempt, deadline) {
            Ok(value) => return Ok(value),
            Err(err) => err,
        };
        if cancel.is_cancelled() {
            return Err(RetryError::Cancelled);
        }
        let backoff_until = Deadline::after(policy.backoff);
        if !is_retryable(&error) || attempt >= max_attempts || backoff_until >= deadline {
            return Err(RetryError::Failed { error, attempt });
        }
        cancel
            .sleep_until(backoff_until)
            .map_err(|_| RetryError::Cancelled)?;
        attempt += 1;
    }
}

macro_rules! cancel_registration {
    ($($name:ident => $field:ident),+ $(,)?) => {
        $(
            pub struct $name(CancelToken, u64);
            impl Drop for $name {
                fn drop(&mut self) {
                    if !self.0.is_cancelled() {
                        self.0.lock().$field.remove(&self.1);
                    }
                }
            }
        )+
    };
}

cancel_registration!(
    SocketRegistration => sockets,
    ConnectRegistration => connects,
    CancelCallbackRegistration => callbacks,
);

// Keep every role, its OS name and its admission policy in one place.
// Derive the slot count from the same list used for the enum discriminants.
macro_rules! thread_roles {
    ($($role:ident => ($name:literal, $cap:expr)),+ $(,)?) => {
        /// Complete enumeration of OS thread roles permitted in production builds.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        #[repr(usize)]
        pub enum ThreadRole { $($role),+ }

        impl ThreadRole {
            pub const COUNT: usize = [$($name),+].len();

            /// Canonical OS thread name (or prefix for suffixed actor/pool roles).
            pub const fn base_name(self) -> &'static str {
                match self { $(Self::$role => $name),+ }
            }

            /// A pool or ledger enforces the budget for roles without a process cap.
            const fn process_cap(self) -> Option<usize> {
                match self { $(Self::$role => $cap),+ }
            }
        }
    };
}

thread_roles! {
    SingleInstanceIpc => ("iris-open-files", Some(budget::SINGLE_INSTANCE_THREADS)),
    ProfileWriter => ("iris-profile", None),
    PhotoRecycle => ("iris-recycle", Some(1)),
    VideoSurface => ("iris-video", None),
    MpvEventPump => ("iris-mpv-events", None),
    MediaRelayListener => ("iris-media-relay", None),
    MediaRelayReaper => ("iris-relay-reap", None),
    MediaRelayWorker => ("iris-media-request", None),
    SystemDnsWorker => ("iris-http-dns", Some(budget::SYSTEM_DNS_WORKERS_GLOBAL)),
    WasmEpochTimer => ("iris-wasm-epoch", None),
    ArtifactCleanup => ("iris-artifact-cleanup", None),
    PluginCoordinator => ("iris-plugin-coordinator", None),
    PluginStoreActor => ("iris-plugin-", None),
    PluginPoolWorker => ("iris-plugin-", None),
    PluginAuthCallback => ("iris-plugin-auth", None),
    PluginOriginDns => ("iris-origin-dns", None),
    PluginSocketPump => ("iris-plugin-socket", None),
    PluginRelayListener => ("iris-plugin-relay", None),
    PluginRelayWorker => ("iris-plugin-range", None),
    AppUpdater => ("iris-updater", Some(budget::APP_UPDATER_THREADS)),
    PluginUpdater => ("iris-plugin-updater", None),
    HlsProbeWorker => ("iris-hls-probe", Some(budget::HLS_PROBE_WORKERS_GLOBAL)),
    VideoPreviewWorker => ("iris-video-preview", None),
}

static LIVE_THREADS: [AtomicUsize; ThreadRole::COUNT] =
    [const { AtomicUsize::new(0) }; ThreadRole::COUNT];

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
    spawn_thread_named(role, "", f)
}

/// Spawns a registered OS thread with a dynamic suffix appended to [`ThreadRole::base_name`].
pub fn spawn_thread_named<F, T>(role: ThreadRole, suffix: &str, f: F) -> io::Result<JoinHandle<T>>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let lease = ThreadLease::acquire(role)?;
    let name = format!("{}{suffix}", role.base_name());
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
        let handle = spawn_thread(ThreadRole::SingleInstanceIpc, move || {
            worker_barrier.wait();
            worker_barrier.wait();
        })
        .unwrap();

        barrier.wait();
        assert_eq!(live_threads(ThreadRole::SingleInstanceIpc), 1);

        let second = spawn_thread(ThreadRole::SingleInstanceIpc, || {});
        assert_eq!(second.unwrap_err().kind(), io::ErrorKind::WouldBlock);

        barrier.wait();
        handle.join().unwrap();
        assert_eq!(live_threads(ThreadRole::SingleInstanceIpc), 0);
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
        let policy = |max_attempts, timeout, backoff| RetryPolicy {
            max_attempts,
            timeout,
            backoff,
        };

        let mut seen = Vec::new();
        let value = retry_with_deadline(
            &CancelToken::new(),
            policy(3, Duration::from_secs(5), Duration::from_millis(5)),
            |attempt, deadline| {
                seen.push(deadline);
                (attempt >= 2).then_some(42).ok_or("transient")
            },
            |err| *err == "transient",
        )
        .unwrap();
        assert_eq!((value, seen.len(), seen[0]), (42, 2, seen[1]));

        let mut calls = 0u32;
        let err = retry_with_deadline(
            &CancelToken::new(),
            policy(4, Duration::from_secs(5), Duration::from_millis(50)),
            |_, _| -> Result<(), &'static str> {
                calls += 1;
                Err("fatal")
            },
            |err| *err == "transient",
        )
        .unwrap_err();
        assert_eq!(
            (calls, err),
            (
                1,
                RetryError::Failed {
                    error: "fatal",
                    attempt: 1
                }
            )
        );

        let (started, mut attempts) = (Instant::now(), 0u32);
        let err = retry_with_deadline(
            &CancelToken::new(),
            policy(5, Duration::from_millis(20), Duration::from_millis(500)),
            |_, _| -> Result<(), &'static str> {
                attempts += 1;
                Err("transient")
            },
            |_| true,
        )
        .unwrap_err();
        assert_eq!(
            (attempts, err),
            (
                1,
                RetryError::Failed {
                    error: "transient",
                    attempt: 1
                }
            )
        );
        assert!(started.elapsed() < Duration::from_millis(250));

        let cancel = CancelToken::new();
        let cancel_bg = cancel.clone();
        let started = Instant::now();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            cancel_bg.cancel();
        });
        let err = retry_with_deadline(
            &cancel,
            policy(3, Duration::from_secs(10), Duration::from_secs(5)),
            |_, _| -> Result<(), &'static str> { Err("transient") },
            |_| true,
        )
        .unwrap_err();
        canceller.join().unwrap();
        assert_eq!(err, RetryError::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn deadline_after_saturates_cleanly_on_duration_max_without_panicking() {
        let far = Deadline::after(Duration::MAX);
        assert!(!far.is_expired());
        let rem = far
            .remaining()
            .expect("saturated deadline must lie in the future");
        assert!(rem >= Duration::from_secs(86_400 * 365));
        assert_eq!(
            far.remaining_capped(Duration::from_secs(10)).unwrap(),
            Duration::from_secs(10)
        );
    }

    #[test]
    fn cancelled_children_are_pruned_from_long_lived_parent_token() {
        let root = CancelToken::new();
        let mut retained_cancelled = Vec::with_capacity(64);
        for _ in 0..64 {
            let child = root.child().unwrap();
            assert!(child.cancel());
            retained_cancelled.push(child);
        }
        let already_cancelled = CancelToken::new();
        already_cancelled.cancel();
        root.link(&already_cancelled).unwrap();
        assert_eq!(root.lock().children.len(), 0);
        drop(retained_cancelled);
    }
}
