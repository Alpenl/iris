//! Lazy, bounded commands for locally reviewed, signed releases.
//! The in-process interpreter is never an entry point for arbitrary packages,
//! network or local media access. A command keeps the existing UI session.
mod lane;
mod script;
mod viewer;
pub use script::{
    ScriptCallbackRequest, ScriptCommandRequest, ScriptPanelRequest, ScriptPending, ScriptReady,
    ScriptSourceRequest,
};
pub use viewer::ViewerRequest;
#[cfg(test)]
mod tests;
pub use crate::runtime::{
    PHOTO_COMPARE, declares_overlay, declares_panel, declares_script_command, declares_script_panel,
};
use crate::{
    Capability,
    catalog::LocalTrust,
    grants::{Access, Binding, Requester, Scope},
    install::{InstallStore, SelectedRelease},
    manifest::{ManifestIndex, Registration},
    runtime::{Completion, Invocation},
    script::{
        MediaStateStore, ScriptEffects, ScriptPanelRender, ScriptRuntimeError, ScriptViewerReader,
        ScriptViewerResult,
    },
    session::{Session, SessionId},
};
pub use iris_api::v2::{
    CHUNK_LIMIT, ErrorCode, HostCommand, VIEWER_MAX_BYTES, VIEWER_MAX_READS, ViewerResult,
    ViewerSpec,
};
pub use iris_api::{Color, OverlayNode, TextAlign};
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
    Overlay { media: u64, view: u64 },
    ComparePhotos { source: u64, revision: u64 },
    DockPanel { media: u64, revision: u64 },
}

impl Mode {
    fn media_target(scope: Scope) -> Option<(u64, u64)> {
        let Scope::Normal {
            profile,
            window,
            media,
            view,
        } = scope
        else {
            return None;
        };
        (![profile, window, media, view].contains(&0)).then_some((media, view))
    }

    /// An overlay is authorized for one visible media load in one view.
    pub fn overlay(scope: Scope) -> Option<(Self, Access)> {
        let (media, view) = Self::media_target(scope)?;
        let mode = Self::Overlay { media, view };
        let access = Access::local(Capability::UiOverlay, Requester::User, media, view);
        Some((mode, access))
    }

    pub fn comparison(folder: crate::culling::Folder) -> Self {
        Self::ComparePhotos {
            source: folder.source,
            revision: folder.revision,
        }
    }

    fn accepts(self, scope: Scope, id: &str) -> bool {
        match self {
            Self::PreviewNotifications => matches!(scope, Scope::Normal { .. }),
            Self::Overlay { media, view } => Self::media_target(scope) == Some((media, view)),
            Self::ComparePhotos { .. } => {
                id == PHOTO_COMPARE && Self::media_target(scope).is_some()
            }
            Self::DockPanel { media, .. } => {
                Self::media_target(scope).is_some_and(|(target, _)| target == media)
            }
        }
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
    selection.verify(trust).map_err(|_| ErrorCode::Denied)
}

#[derive(Default)]
pub struct Runner {
    lanes: Vec<Lane>,
    media_state: MediaStateStore,
}

impl Runner {
    pub fn supports(mode: Mode, access: Access) -> bool {
        let (capability, resource, revision) = match mode {
            Mode::PreviewNotifications => {
                return access.requester == Requester::User
                    && access.capability == Capability::Notifications;
            }
            Mode::ComparePhotos { source, revision } => (Capability::UiModal, source, revision),
            Mode::Overlay { media, view } => (Capability::UiOverlay, media, view),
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
        (store, selected, trust): &Installation,
        owner: &Registration,
    ) -> Result<Option<lane::Reservation>, ErrorCode> {
        let manifest = index.get(owner).ok_or(ErrorCode::StaleHandle)?;
        if !store.owns_selection(selected)
            || !selected.matches_registration(owner)
            || selected.version() != manifest.version
        {
            return Err(ErrorCode::StaleHandle);
        }
        selected
            .verify_manifest(manifest, trust)
            .map_err(|_| ErrorCode::Denied)?;
        self.reap_lanes();
        for lane in &self.lanes {
            if let Some(slot) = lane.reserve(session, selected)? {
                return Ok(Some(slot));
            }
        }
        (self.lanes.len() < LANES)
            .then_some(None)
            .ok_or(ErrorCode::Backpressure)
    }

    fn reap_lanes(&mut self) {
        let mut i = 0;
        while i < self.lanes.len() {
            if self.lanes[i].finished() || self.lanes[i].try_reap_idle() {
                let _ = self.lanes.swap_remove(i).join();
            } else {
                i += 1;
            }
        }
    }

    fn acquire_slot(
        &mut self,
        session: &Session,
        selected: &SelectedRelease,
        scope: Scope,
        worker: &CancelToken,
        existing: Option<lane::Reservation>,
    ) -> Result<lane::Reservation, ErrorCode> {
        if let Some(slot) = existing {
            return Ok(slot);
        }
        let window_id = match scope {
            Scope::Normal { window, .. } => window,
            _ => 0,
        };
        let lane = Lane::start(
            session.identity(),
            selected.clone(),
            window_id,
            worker.clone(),
        )?;
        let slot = lane.reserve(session, selected)?;
        self.lanes.push(lane);
        slot.ok_or(ErrorCode::Cancelled)
    }

    fn enqueue(
        &mut self,
        session: &mut Session,
        installation: Installation,
        existing: Option<lane::Reservation>,
        mut invocation: Invocation,
        action: Action,
    ) -> Result<Pending, ErrorCode> {
        let identity = session.identity();
        let (worker, cancel) = (
            invocation.call().worker().clone(),
            invocation.call().cancel_token().clone(),
        );
        let slot = match self.acquire_slot(
            session,
            &installation.1,
            invocation.scope(),
            &worker,
            existing,
        ) {
            Ok(slot) => slot,
            Err(err) => {
                session.abort_unassigned(invocation.call());
                return Err(err);
            }
        };
        invocation.assigned();
        let (send, recv) = async_channel::bounded(1);
        let ticket = Ticket::new(
            invocation.call().deadline(),
            worker,
            cancel.clone(),
            ReplySlot::Wasm(send),
        );
        slot.push(Job::Wasm(Box::new(WasmJob {
            identity,
            installation,
            invocation,
            ticket,
            action,
        })))?;
        Ok(Pending {
            recv,
            cancel,
            received: false,
        })
    }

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
        self.lanes.iter().for_each(Lane::stop);
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        self.stop();
    }
}

type Receipt = Result<Ready, ErrorCode>;

enum ReplySlot {
    Wasm(async_channel::Sender<Receipt>),
    ScriptCommand(async_channel::Sender<script::ScriptReceipt<ScriptEffects>>),
    ScriptPanel(async_channel::Sender<script::ScriptReceipt<ScriptPanelRender>>),
    ScriptViewer(async_channel::Sender<script::ScriptReceipt<ScriptViewerResult>>),
    ScriptSource(async_channel::Sender<script::ScriptReceipt<crate::webdav::SourceOutput>>),
}

impl ReplySlot {
    fn send_error(self, error: ScriptRuntimeError) {
        match self {
            Self::Wasm(send) => {
                let _ = send.try_send(Err(error.error_code()));
            }
            Self::ScriptCommand(send) => {
                let _ = send.try_send(Err(error));
            }
            Self::ScriptPanel(send) => {
                let _ = send.try_send(Err(error));
            }
            Self::ScriptViewer(send) => {
                let _ = send.try_send(Err(error));
            }
            Self::ScriptSource(send) => {
                let _ = send.try_send(Err(error));
            }
        }
    }
}

struct Ticket {
    deadline: Deadline,
    worker: CancelToken,
    cancel: CancelToken,
    returned: AtomicBool,
    send: Mutex<Option<ReplySlot>>,
}

impl Ticket {
    fn new(
        deadline: Deadline,
        worker: CancelToken,
        cancel: CancelToken,
        reply: ReplySlot,
    ) -> Arc<Self> {
        Arc::new(Self {
            deadline,
            worker,
            cancel,
            returned: AtomicBool::new(false),
            send: Mutex::new(Some(reply)),
        })
    }

    fn take_slot(&self) -> Option<ReplySlot> {
        self.send
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn send_with(&self, f: impl FnOnce(ReplySlot)) {
        if let Some(slot) = self.take_slot() {
            f(slot);
        }
    }

    fn fail(&self, error: impl Into<ScriptRuntimeError>, fault: bool) {
        let send = self.take_slot();
        if fault {
            self.worker.cancel();
        }
        if let Some(send) = send {
            send.send_error(error.into());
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
    ScriptViewer(ScriptViewerReader, CancelToken),
}

struct WasmJob {
    identity: SessionId,
    installation: Installation,
    invocation: Invocation,
    ticket: Arc<Ticket>,
    action: Action,
}

enum Job {
    Wasm(Box<WasmJob>),
    Script(Box<script::ScriptJob>),
}

impl Job {
    fn ticket(&self) -> &Arc<Ticket> {
        match self {
            Self::Wasm(job) => &job.ticket,
            Self::Script(job) => &job.ticket,
        }
    }

    fn is_one_shot(&self) -> bool {
        match self {
            Self::Wasm(job) => !matches!(
                job.action,
                Action::Command(Mode::PreviewNotifications | Mode::Overlay { .. })
            ),
            Self::Script(job) => matches!(
                job.action,
                script::ScriptAction::Command { .. }
                    | script::ScriptAction::Viewer { .. }
                    | script::ScriptAction::Source(_)
            ),
        }
    }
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
            session.cancel(self.completion.call());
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
            session.cancel(self.completion.call());
            return Err(ErrorCode::StaleHandle);
        }
        if let Err(err) = self.check() {
            session.cancel(self.completion.call());
            return Err(err);
        }
        self.completion.finish(index, session, scope, access, apply)
    }
}
