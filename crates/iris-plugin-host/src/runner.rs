//! Lazy, bounded commands for locally reviewed, signed releases.
//! The in-process interpreter is never an entry point for arbitrary packages,
//! network or local media access. A command keeps the existing UI session.
mod lane;
mod viewer;
pub use viewer::ViewerRequest;
#[cfg(test)]
mod tests;
pub use crate::runtime::{PHOTO_COMPARE, declares_panel};
use crate::{
    Capability,
    catalog::LocalTrust,
    grants::{Access, Binding, Requester, Scope},
    install::{InstallStore, SelectedRelease, verified_release},
    manifest::{ManifestIndex, Registration},
    runtime::{Completion, Invocation},
    session::{Session, SessionId},
};
pub use iris_api::v2::{
    CHUNK_LIMIT, ErrorCode, HostCommand, VIEWER_MAX_BYTES, VIEWER_MAX_READS, ViewerResult,
    ViewerSpec,
};
use iris_base::rt::{CancelToken, Deadline};
use lane::Lane;
use std::{
    sync::{Arc, Mutex, PoisonError, atomic::AtomicBool},
    time::{Duration, Instant},
};

const LANES: usize = 4;
const CAPACITY: usize = 8;
const MAX_TIME: Duration = Duration::from_secs(10);

pub type Installation = (InstallStore, SelectedRelease, LocalTrust);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    PreviewNotifications,
    ComparePhotos {
        source: u64,
        revision: u64,
    },
    /// Request the host panel named by this command for the current media.
    DockPanel {
        media: u64,
        revision: u64,
    },
}

impl Mode {
    pub fn comparison(folder: crate::culling::Folder) -> Self {
        Self::ComparePhotos {
            source: folder.source,
            revision: folder.revision,
        }
    }

    fn accepts(self, scope: Scope, id: &str) -> bool {
        let Scope::Normal {
            profile,
            window,
            view,
            media,
        } = scope
        else {
            return false;
        };
        let target = match self {
            Self::PreviewNotifications => return true,
            Self::ComparePhotos { .. } => id == PHOTO_COMPARE,
            Self::DockPanel {
                media: approved, ..
            } => media == approved,
        };
        target && ![profile, window, view, media].contains(&0)
    }
}

pub struct Command<'a> {
    pub owner: &'a Registration,
    pub id: &'a str,
    pub binding: &'a Binding,
    pub scope: Scope,
    pub access: Access,
    pub deadline: Instant,
    pub mode: Mode,
}

fn trusted(selection: &SelectedRelease, trust: &LocalTrust) -> Result<(), ErrorCode> {
    let release = verified_release(
        trust,
        selection.id(),
        selection.version(),
        selection.sha256(),
    )
    .map_err(|_| ErrorCode::Denied)?;
    if &release.source != selection.source() {
        return Err(ErrorCode::Denied);
    }
    Ok(())
}

#[derive(Default)]
pub struct Runner {
    lanes: Vec<Lane>,
}

impl Runner {
    pub fn supports(mode: Mode, access: Access) -> bool {
        let (capability, resource, revision) = match mode {
            Mode::PreviewNotifications => {
                return access.requester == Requester::User
                    && access.capability == Capability::Notifications;
            }
            Mode::ComparePhotos { source, revision } => (Capability::UiModal, source, revision),
            Mode::DockPanel { media, revision } => (Capability::UiDockPanel, media, revision),
        };
        resource != 0
            && revision != 0
            && access == Access::local(capability, Requester::User, resource, revision)
    }

    pub fn submit(
        &mut self,
        index: &ManifestIndex,
        session: &mut Session,
        installation: Installation,
        request: Command<'_>,
    ) -> Result<Pending, ErrorCode> {
        let Command {
            owner,
            id,
            binding,
            scope,
            access,
            deadline,
            mode,
        } = request;
        session.expire();
        if !Self::supports(mode, access)
            || !mode.accepts(scope, id)
            || !session.is_enabled(owner)
            || !session.holds(index, access, binding)
        {
            return Err(ErrorCode::Denied);
        }
        let existing = self.route(index, session, &installation, owner)?;
        let invocation = Invocation::begin(
            session,
            index,
            (owner, id),
            binding,
            scope,
            access,
            Deadline::at(deadline).min_duration(MAX_TIME).instant(),
        )?;
        self.enqueue(
            session,
            installation,
            existing,
            invocation,
            Action::Command(mode),
        )
    }

    fn route(
        &mut self,
        index: &ManifestIndex,
        session: &Session,
        installation: &Installation,
        owner: &Registration,
    ) -> Result<Option<lane::Reservation>, ErrorCode> {
        let (store, selected, trust) = installation;
        let manifest = index.get(owner).ok_or(ErrorCode::StaleHandle)?;
        if !store.owns_selection(selected)
            || !selected.matches_registration(owner)
            || selected.version() != manifest.version
        {
            return Err(ErrorCode::StaleHandle);
        }
        trusted(selected, trust)?;
        self.lanes.retain(|lane| !lane.finished());
        for lane in &self.lanes {
            if let Some(slot) = lane.reserve(session, selected)? {
                return Ok(Some(slot));
            }
        }
        if self.lanes.len() >= LANES {
            return Err(ErrorCode::Backpressure);
        }
        Ok(None)
    }

    fn enqueue(
        &mut self,
        session: &Session,
        installation: Installation,
        existing: Option<lane::Reservation>,
        mut invocation: Invocation,
        action: Action,
    ) -> Result<Pending, ErrorCode> {
        let identity = session.identity();
        let worker = invocation.call().worker().clone();
        let cancel = invocation.call().cancel_token().clone();
        let slot = match existing {
            Some(slot) => slot,
            None => {
                let lane = Lane::start(identity.clone(), installation.1.clone(), worker.clone())?;
                let slot = lane.reserve(session, &installation.1)?;
                self.lanes.push(lane);
                slot.ok_or(ErrorCode::Cancelled)?
            }
        };
        invocation.assigned();
        let (send, recv) = async_channel::bounded(1);
        let ticket = Arc::new(Ticket {
            deadline: invocation.call().deadline(),
            worker,
            cancel: cancel.clone(),
            returned: AtomicBool::new(false),
            send: Mutex::new(Some(send)),
        });
        slot.push(Job {
            identity,
            installation,
            invocation,
            ticket,
            action,
        })?;
        Ok(Pending {
            recv,
            cancel,
            received: false,
        })
    }

    /// Join only from a background executor or after the UI loop ends.
    pub fn shutdown(mut self) -> Result<(), ErrorCode> {
        self.stop();
        let mut result = Ok(());
        for lane in self.lanes.drain(..) {
            if lane.join().is_err() {
                result = Err(ErrorCode::Internal);
            }
        }
        result
    }

    fn stop(&self) {
        for lane in &self.lanes {
            lane.stop();
        }
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        self.stop();
    }
}

type Receipt = Result<Ready, ErrorCode>;

struct Ticket {
    deadline: Deadline,
    worker: CancelToken,
    cancel: CancelToken,
    // The timer can wake a cancelled waiter before the host reader exits.
    // Only the serial worker knows when that request has actually returned.
    returned: AtomicBool,
    send: Mutex<Option<async_channel::Sender<Receipt>>>,
}

impl Ticket {
    fn respond(&self, reply: Receipt) {
        let send = self
            .send
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(send) = send {
            let _ = send.try_send(reply);
        }
    }

    fn fault(&self, error: ErrorCode) {
        // Reserve this receipt before cancellation wakes other waiters.
        let send = self
            .send
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        self.worker.cancel();
        if let Some(send) = send {
            let _ = send.try_send(Err(error));
        }
    }

    fn check(&self) -> Result<(), ErrorCode> {
        if self.deadline.is_expired() {
            Err(ErrorCode::Timeout)
        } else if self.worker.is_cancelled() || self.cancel.is_cancelled() {
            Err(ErrorCode::Cancelled)
        } else {
            Ok(())
        }
    }
}

enum Action {
    Command(Mode),
    Viewer(crate::wasm::ViewerWork, CancelToken),
}

struct Job {
    identity: SessionId,
    installation: Installation,
    invocation: Invocation,
    ticket: Arc<Ticket>,
    action: Action,
}

#[must_use = "dropping the pending command cancels it"]
pub struct Pending {
    recv: async_channel::Receiver<Receipt>,
    cancel: CancelToken,
    received: bool,
}

impl Pending {
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    pub async fn recv(mut self) -> Receipt {
        let ready = self.recv.recv().await.map_err(|_| ErrorCode::Internal)??;
        // A queued reply may outlive its input, worker, or approval. In
        // particular, the viewer performs a local file check before finish.
        ready.check()?;
        self.received = true;
        Ok(ready)
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.received {
            self.cancel.cancel();
        }
    }
}

/// A result carries no permission to apply itself. The owner must supply
/// the current selection, session and window again, in one UI update.
#[must_use]
pub struct Ready {
    identity: SessionId,
    selected: SelectedRelease,
    trust: LocalTrust,
    completion: Completion,
    ticket: Arc<Ticket>,
    viewer_input: Option<CancelToken>,
}

impl Ready {
    fn check(&self) -> Result<(), ErrorCode> {
        self.ticket.check()?;
        trusted(&self.selected, &self.trust)?;
        self.ticket.check()
    }

    pub fn finish<T>(
        self,
        index: &ManifestIndex,
        session: &mut Session,
        current: &SelectedRelease,
        scope: Scope,
        access: Access,
        apply: impl FnOnce(&[HostCommand]) -> T,
    ) -> Result<T, ErrorCode> {
        if self.viewer_input.is_some() {
            return Err(ErrorCode::Denied);
        }
        self.apply(index, session, current, scope, access, apply)
    }

    fn apply<T>(
        self,
        index: &ManifestIndex,
        session: &mut Session,
        current: &SelectedRelease,
        scope: Scope,
        access: Access,
        apply: impl FnOnce(&[HostCommand]) -> T,
    ) -> Result<T, ErrorCode> {
        if !self.identity.belongs_to(session) || !self.selected.same_selection(current) {
            return Err(ErrorCode::StaleHandle);
        }
        self.check()?;
        self.completion.finish(index, session, scope, access, apply)
    }
}
