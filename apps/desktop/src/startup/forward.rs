//! Persistent ordinary profiles only. The ordinary writer election happens
//! first. A secondary process can request a local open but never takes a
//! second writer lease, discovers another profile or controls a player.
use super::{Mode, ProfileAction, Scope};
use crate::profile::ProfileClient;
use async_channel::Receiver;
use iris_app::LocalBatch;
use iris_base::rt::CancelToken;
use std::{
    sync::{Arc, Condvar, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant},
};

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod files;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod peer;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod unix;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use unix as transport;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as transport;

/// Poll nonblocking I/O without extending the operation's original deadline.
/// Cancelling the owner wakes the wait even if the peer stays silent.
#[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
fn wait_for_io(stop: &CancelToken, until: Instant) -> std::io::Result<()> {
    use iris_base::rt::Deadline;
    use std::io::ErrorKind;
    let end = Deadline::at(until);
    stop.sleep_until(end.min_duration(Duration::from_millis(5)))
        .map_err(|_| ErrorKind::Interrupted)?;
    if end.is_expired() {
        return Err(ErrorKind::TimedOut.into());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Handoff {
    Pending,
    Checking,
    Accepted,
    Revoked,
}

struct Gate {
    state: Mutex<Handoff>,
    changed: Condvar,
}

impl Gate {
    fn new() -> Self {
        Self {
            state: Mutex::new(Handoff::Pending),
            changed: Condvar::new(),
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
fn wait_for_handoff(gate: &Gate, stop: &CancelToken, mut is_live: impl FnMut() -> bool) -> bool {
    let Ok(mut state) = gate.state.lock() else {
        return false;
    };
    loop {
        match *state {
            Handoff::Pending => {
                if stop.is_cancelled() || !is_live() {
                    *state = Handoff::Revoked;
                    gate.changed.notify_all();
                    return false;
                }
                let Ok((next, _)) = gate.changed.wait_timeout(state, Duration::from_millis(15))
                else {
                    return false;
                };
                state = next;
            }
            Handoff::Checking => {
                let ok = !stop.is_cancelled() && is_live();
                *state = if ok {
                    Handoff::Accepted
                } else {
                    Handoff::Revoked
                };
                gate.changed.notify_all();
                return ok;
            }
            Handoff::Accepted => return !stop.is_cancelled() && is_live(),
            Handoff::Revoked => return false,
        }
    }
}

fn eligible(scope: &Scope) -> bool {
    !cfg!(feature = "devtools")
        && scope.mode == Mode::Normal
        && scope
            .persistent
            .as_ref()
            .is_some_and(|p| p.action == ProfileAction::Window)
}

/// Called only for the typed Busy result. Missing support, no paths,
/// maintenance and private or development launches retain the busy error.
pub(crate) fn send(scope: &Scope, batch: &LocalBatch) -> Option<Result<(), &'static str>> {
    if !eligible(scope) || batch.items().is_empty() {
        return None;
    }
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    {
        let payload = files::encode(batch)?;
        let portable = scope.persistent.as_ref()?.portable;
        let parent = scope.profile_parent()?;
        #[cfg(not(windows))]
        let endpoint = {
            let (root, id) = iris_data::Profile::occupied(&parent, portable).ok()?;
            transport::Endpoint::new(&root, id).ok()?
        };
        #[cfg(windows)]
        let endpoint = {
            let endpoint = transport::Endpoint::new(&parent, portable).ok()?;
            // Reopen checks the existing marker and lock without creating
            // anything. Refuse read-only, stale or already released profiles.
            if !matches!(
                iris_data::Profile::reopen(&parent, iris_data::ProfileMode::Normal, portable),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
            ) {
                return None;
            }
            endpoint
        };
        Some(endpoint.send(&payload).map_err(
            |_| "local media open was not confirmed. Check the existing window before retrying",
        ))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    None
}

pub(crate) struct Open {
    batch: Option<LocalBatch>,
    owner: ProfileClient,
    until: Instant,
    stop: CancelToken,
    gate: Arc<Gate>,
}

impl Drop for Open {
    fn drop(&mut self) {
        if let Ok(mut state) = self.gate.state.lock()
            && *state == Handoff::Pending
        {
            *state = Handoff::Revoked;
            self.gate.changed.notify_all();
        }
    }
}

impl Open {
    fn live(&self) -> bool {
        Instant::now() < self.until
            && !self.stop.is_cancelled()
            && self
                .gate
                .state
                .lock()
                .is_ok_and(|state| *state == Handoff::Pending)
    }

    fn commit(&mut self) -> Option<LocalBatch> {
        if Instant::now() >= self.until || self.stop.is_cancelled() {
            return None;
        }
        let Ok(mut state) = self.gate.state.lock() else {
            return None;
        };
        if *state != Handoff::Pending {
            return None;
        }
        *state = Handoff::Checking;
        self.gate.changed.notify_all();
        // `serve` is parked exclusively on this handoff and only performs
        // nonblocking liveness checks before transitioning out of `Checking`.
        let deadline = self.until.min(Instant::now() + Duration::from_millis(200));
        while *state == Handoff::Checking {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                *state = Handoff::Revoked;
                self.gate.changed.notify_all();
                return None;
            };
            let Ok((next, _)) = self.gate.changed.wait_timeout(state, remaining) else {
                return None;
            };
            state = next;
        }
        if *state == Handoff::Accepted && !self.stop.is_cancelled() {
            self.batch.take()
        } else {
            None
        }
    }

    /// The profile writer still owns the original lock and identity. A
    /// replaced directory, a full writer queue or shutdown rejects the open.
    pub(crate) async fn verified(self) -> Option<Self> {
        if !self.live() {
            return None;
        }
        #[cfg(windows)]
        let proof = self
            .owner
            .submit(|db| db.profile().root().is_ok_and(transport::writable))
            .ok()?;
        #[cfg(not(windows))]
        let proof = self.owner.submit(|db| db.profile().root().is_ok()).ok()?;
        (proof.recv().await.ok()? && self.live()).then_some(self)
    }

    /// Consuming the request makes a second foreground delivery impossible.
    /// Acknowledgement means the matching window accepted this gesture,
    /// not that the decoder has already produced its first frame.
    pub(crate) fn deliver(
        mut self,
        current: Option<ProfileClient>,
        apply: impl FnOnce(LocalBatch),
    ) -> bool {
        if !current.is_some_and(|client| {
            client.profile_id() == self.owner.profile_id()
                && client.session_id() == self.owner.session_id()
        }) {
            return false;
        }
        let Some(batch) = self.commit() else {
            return false;
        };
        apply(batch);
        true
    }
}

pub(crate) struct Service {
    stop: CancelToken,
    thread: Option<JoinHandle<()>>,
}

impl Service {
    pub(crate) fn stop_token(&self) -> CancelToken {
        self.stop.clone()
    }

    fn join(&mut self) -> bool {
        self.stop.cancel();
        self.thread
            .take()
            .is_none_or(|thread| thread.join().is_ok())
    }

    pub(crate) fn shutdown(mut self) -> bool {
        self.join()
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.join();
    }
}

/// Failure to offer forwarding cannot make the locked primary unusable.
/// Unsupported platforms keep rejecting the second writer.
pub(crate) async fn listen(
    scope: &Scope,
    owner: ProfileClient,
) -> Option<(Service, Receiver<Open>)> {
    if !eligible(scope) {
        return None;
    }
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    {
        use iris_base::rt::{ThreadRole, spawn_thread};
        let root = owner
            .submit(|db| db.profile().root().map(std::path::Path::to_owned))
            .ok()?
            .recv()
            .await
            .ok()?
            .ok()?;
        #[cfg(not(windows))]
        let endpoint = transport::Endpoint::new(&root, owner.profile_id()).ok()?;
        #[cfg(windows)]
        let endpoint = {
            let parent = scope.profile_parent()?;
            if root.parent() != Some(parent.as_path()) || !transport::writable(&root) {
                return None;
            }
            transport::Endpoint::new(&parent, scope.persistent.as_ref()?.portable).ok()?
        };
        let socket = endpoint.listen().ok()?;
        let (sender, inbox) = async_channel::bounded(1);
        let stop = CancelToken::new();
        let cancel = stop.clone();
        let thread = spawn_thread(ThreadRole::SingleInstanceIpc, move || {
            serve(socket, owner, sender, cancel);
        })
        .ok()?;
        Some((
            Service {
                stop,
                thread: Some(thread),
            },
            inbox,
        ))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        drop(owner);
        None
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn serve(
    socket: transport::Listener,
    owner: ProfileClient,
    sender: async_channel::Sender<Open>,
    stop: CancelToken,
) {
    use iris_base::rt::Deadline;
    while !stop.is_cancelled() && !sender.is_closed() {
        let Ok((payload, mut reply)) = socket.receive(&stop) else {
            let _ = stop.sleep_until(Deadline::after(Duration::from_millis(80)));
            continue;
        };
        let Some(batch) = files::decode(&payload) else {
            continue;
        };
        let gate = Arc::new(Gate::new());
        let open = Open {
            batch: Some(batch),
            owner: owner.clone(),
            until: reply.expires(),
            stop: stop.clone(),
            gate: Arc::clone(&gate),
        };
        if !reply.live() || sender.try_send(open).is_err() {
            continue;
        }
        if wait_for_handoff(&gate, &stop, || reply.live()) {
            let _ = reply.acknowledge();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::ProfileWorker;
    use futures::executor::block_on;
    use iris_app::LocalInput;
    use iris_data::ProfileMode;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn io_poll_stops_on_cancellation_or_an_expired_deadline() {
        let stop = CancelToken::new();
        let expired = wait_for_io(&stop, Instant::now()).unwrap_err();
        assert_eq!(expired.kind(), std::io::ErrorKind::TimedOut);
        let pending = stop.child().unwrap();
        stop.cancel();
        let until = Instant::now() + Duration::from_secs(5);
        let cancelled = wait_for_io(&pending, until).unwrap_err();
        assert_eq!(cancelled.kind(), std::io::ErrorKind::Interrupted);
    }

    #[test]
    fn deliver_commits_atomically_and_rejects_disconnected_or_cancelled_handoffs() {
        let dir = tempfile::TempDir::new().unwrap();
        let worker = block_on(ProfileWorker::start(
            dir.path().to_owned(),
            ProfileMode::Normal,
        ))
        .unwrap();
        let client = worker.client();
        let make_open = |stop: CancelToken, gate: Arc<Gate>, until: Instant| Open {
            batch: Some(LocalBatch::route([LocalInput::File(
                dir.path().join("clip.mp4"),
            )])),
            owner: client.clone(),
            until,
            stop,
            gate,
        };

        // 1a. Peer disconnects / EOF BEFORE deliver runs (server already exited):
        //     deliver must NOT call `apply` (prevents ghost window).
        let stop = CancelToken::new();
        let gate = Arc::new(Gate::new());
        let open = make_open(
            stop.clone(),
            Arc::clone(&gate),
            Instant::now() + Duration::from_secs(2),
        );
        assert!(!wait_for_handoff(&gate, &stop, || false));
        let mut applied = false;
        let delivered = open.deliver(Some(client.clone()), |_| applied = true);
        assert!(!delivered && !applied);

        // 1b. Peer disconnects / EOF concurrently right before deliver commits:
        //     serve observes `!is_live()`, revokes the handoff, and deliver never calls `apply`.
        let stop = CancelToken::new();
        let gate = Arc::new(Gate::new());
        let peer_alive = Arc::new(AtomicBool::new(true));
        let open = make_open(
            stop.clone(),
            Arc::clone(&gate),
            Instant::now() + Duration::from_secs(2),
        );
        let mut applied = false;
        let (delivered, acked) = std::thread::scope(|s| {
            let gate_s = Arc::clone(&gate);
            let stop_s = stop.clone();
            let alive_s = Arc::clone(&peer_alive);
            let server = s.spawn(move || {
                wait_for_handoff(&gate_s, &stop_s, || alive_s.load(Ordering::SeqCst))
            });
            peer_alive.store(false, Ordering::SeqCst);
            let delivered = open.deliver(Some(client.clone()), |_| applied = true);
            (delivered, server.join().unwrap())
        });
        assert!(!delivered && !applied && !acked);

        // 2. Shutdown cancels `stop` before deliver runs: neither apply nor ack happens.
        let stop = CancelToken::new();
        let gate = Arc::new(Gate::new());
        let open = make_open(
            stop.clone(),
            Arc::clone(&gate),
            Instant::now() + Duration::from_secs(2),
        );
        let mut applied = false;
        let (delivered, acked) = std::thread::scope(|s| {
            let gate_s = Arc::clone(&gate);
            let stop_s = stop.clone();
            let server = s.spawn(move || wait_for_handoff(&gate_s, &stop_s, || true));
            stop.cancel();
            let delivered = open.deliver(Some(client.clone()), |_| applied = true);
            (delivered, server.join().unwrap())
        });
        assert!(!delivered && !applied && !acked);

        // 3. Open dropped (e.g. rejected during leave_notes flush): server wakes promptly with no ack.
        let stop = CancelToken::new();
        let gate = Arc::new(Gate::new());
        let open = make_open(
            stop.clone(),
            Arc::clone(&gate),
            Instant::now() + Duration::from_secs(2),
        );
        let started = Instant::now();
        let acked = std::thread::scope(|s| {
            let gate_s = Arc::clone(&gate);
            let stop_s = stop.clone();
            let server = s.spawn(move || wait_for_handoff(&gate_s, &stop_s, || true));
            drop(open);
            server.join().unwrap()
        });
        assert!(!acked && started.elapsed() < Duration::from_millis(200));

        // 4. Normal control: live peer + live owner commits once and acknowledges.
        let stop = CancelToken::new();
        let gate = Arc::new(Gate::new());
        let open = make_open(
            stop.clone(),
            Arc::clone(&gate),
            Instant::now() + Duration::from_secs(2),
        );
        let mut applied = false;
        let (delivered, acked) = std::thread::scope(|s| {
            let gate_s = Arc::clone(&gate);
            let stop_s = stop.clone();
            let server = s.spawn(move || wait_for_handoff(&gate_s, &stop_s, || true));
            let delivered = open.deliver(Some(client.clone()), |_| applied = true);
            (delivered, server.join().unwrap())
        });
        assert!(delivered && applied && acked);

        worker.shutdown().unwrap();
    }
}
