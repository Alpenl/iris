//! Persistent ordinary profiles only. The ordinary writer election happens
//! first. A secondary process can request a local open but never takes a
//! second writer lease, discovers another profile or controls a player.
use super::{Mode, ProfileAction, Scope};
use crate::profile::ProfileClient;
use async_channel::Receiver;
use iris_app::LocalBatch;
use iris_base::rt::CancelToken;
use std::{sync::mpsc, thread::JoinHandle, time::Instant};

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
/// Cancelling the owner wakes the wait even if the pipe stays silent.
#[cfg(any(windows, test))]
fn wait_for_io(stop: &CancelToken, until: Instant) -> std::io::Result<()> {
    use iris_base::rt::Deadline;
    use std::{io::ErrorKind, time::Duration};
    let end = Deadline::at(until);
    stop.sleep_until(end.min_duration(Duration::from_millis(5)))
        .map_err(|_| ErrorKind::Interrupted)?;
    if end.is_expired() {
        return Err(ErrorKind::TimedOut.into());
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn io_poll_stops_on_cancellation_or_an_expired_deadline() {
    let stop = CancelToken::new();
    let expired = wait_for_io(&stop, Instant::now()).unwrap_err();
    assert_eq!(expired.kind(), std::io::ErrorKind::TimedOut);
    let pending = stop.child().unwrap();
    stop.cancel();
    let until = Instant::now() + std::time::Duration::from_secs(5);
    let cancelled = wait_for_io(&pending, until).unwrap_err();
    assert_eq!(cancelled.kind(), std::io::ErrorKind::Interrupted);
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
    batch: LocalBatch,
    owner: ProfileClient,
    until: Instant,
    revoked: CancelToken,
    done: mpsc::SyncSender<()>,
}

impl Open {
    fn live(&self) -> bool {
        Instant::now() < self.until && !self.revoked.is_cancelled()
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
        self,
        current: Option<ProfileClient>,
        apply: impl FnOnce(LocalBatch),
    ) -> bool {
        if self.live()
            && current.is_some_and(|client| {
                client.profile_id() == self.owner.profile_id()
                    && client.session_id() == self.owner.session_id()
            })
        {
            apply(self.batch);
            let _ = self.done.try_send(());
            return true;
        }
        false
    }
}

pub(crate) struct Service {
    stop: CancelToken,
    thread: Option<JoinHandle<()>>,
}

impl Service {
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
    use std::time::Duration;
    while !stop.is_cancelled() && !sender.is_closed() {
        #[cfg(windows)]
        let incoming = socket.receive(&stop);
        #[cfg(not(windows))]
        let incoming = socket.receive();
        let Ok((payload, mut reply)) = incoming else {
            let _ = stop.sleep_until(Deadline::after(Duration::from_millis(80)));
            continue;
        };
        let Some(batch) = files::decode(&payload) else {
            continue;
        };
        let Ok(revoked) = stop.child() else { break };
        let (done, pending) = mpsc::sync_channel(1);
        let open = Open {
            batch,
            owner: owner.clone(),
            until: reply.expires(),
            revoked: revoked.clone(),
            done,
        };
        if !reply.live() || sender.try_send(open).is_err() {
            continue;
        }
        while !stop.is_cancelled() && reply.live() {
            match pending.recv_timeout(Duration::from_millis(15)) {
                Ok(()) => {
                    let _ = reply.acknowledge();
                    break;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        revoked.cancel();
    }
}
