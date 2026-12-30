//! Sandboxed script command, panel, interactive callback, and viewer submission
//! on the existing `Runner` / `Lane` worker pool (`ThreadRole::PluginPoolWorker`).

use super::{Installation, Job, MAX_TIME, ReplySlot, Runner, Ticket, lane, trusted};
use crate::{
    Capability,
    catalog::{
        LocalTrust,
        viewers::{Input, Offer},
    },
    grants::{Access, Binding, Requester, Scope},
    install::SelectedRelease,
    manifest::{Manifest, ManifestIndex, PackageEntry, Registration, supports_viewer},
    runner::ViewerRequest,
    runtime::{declares_script_command, declares_script_panel},
    script::{
        CallbackId, EntryExport, Limits, MediaStateStore, PermissionGrant, ScriptEffects,
        ScriptError, ScriptExecution, ScriptPanelRender, ScriptRuntimeError, ScriptSessionToken,
        ScriptViewerReader, ScriptViewerResult,
    },
    session::{Call, Session, SessionId},
};
use iris_api::v2::{ErrorCode, MESSAGE_LIMIT};
use iris_base::{
    bounded_json,
    rt::{CancelToken, Deadline},
};
use iris_core::resource::ReadError;
use std::{
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Instant,
};

pub(super) type ScriptReceipt<T> = Result<ScriptReady<T>, ScriptRuntimeError>;

/// Request to execute a verified script package's `run(iris)` or `activate(context)` export.
pub struct ScriptCommandRequest<'a> {
    pub owner: &'a Registration,
    pub command_id: &'a str,
    pub entry: Option<EntryExport>,
    pub scope: Scope,
    pub primary: (Access, &'a Binding),
    pub extra_grants: &'a [(Access, Binding)],
    pub deadline: Instant,
    pub limits: Limits,
}

/// Request to render a verified script package's `panel(ui, context)` export on a live lane.
pub struct ScriptPanelRequest<'a> {
    pub owner: &'a Registration,
    pub panel_id: &'a str,
    pub scope: Scope,
    pub primary: (Access, &'a Binding),
    pub extra_grants: &'a [(Access, Binding)],
    pub deadline: Instant,
    pub limits: Limits,
}

/// Request to invoke a live callback registered by a previously rendered script panel.
pub struct ScriptCallbackRequest<'a> {
    pub owner: &'a Registration,
    pub token: &'a ScriptSessionToken,
    pub callback_id: CallbackId,
    pub scope: Scope,
    pub primary: (Access, &'a Binding),
    pub extra_grants: &'a [(Access, Binding)],
    pub deadline: Instant,
    pub limits: Limits,
}

pub(super) enum ScriptAction {
    Command {
        entry: Option<EntryExport>,
    },
    RenderPanel,
    InvokeCallback {
        token: ScriptSessionToken,
        callback_id: CallbackId,
    },
    Viewer {
        reader: ScriptViewerReader,
        input_token: CancelToken,
    },
}

pub(super) struct ScriptCallGuard {
    call: Call,
    assigned: bool,
    dispatched: bool,
}

impl ScriptCallGuard {
    fn new(call: Call) -> Self {
        Self {
            call,
            assigned: false,
            dispatched: false,
        }
    }

    pub(super) fn assigned(&mut self) {
        self.assigned = true;
    }

    pub(super) fn dispatched(&mut self) {
        self.dispatched = true;
    }

    pub(super) fn call(&self) -> &Call {
        &self.call
    }

    pub(super) fn into_call(mut self) -> Call {
        self.dispatched = true;
        self.call.clone()
    }
}

impl Drop for ScriptCallGuard {
    fn drop(&mut self) {
        if !self.dispatched {
            self.call.cancel_token().cancel();
            if self.call.starts_worker() && !self.assigned {
                self.call.worker().cancel();
            }
        }
    }
}

pub(super) struct ScriptJob {
    pub(super) identity: SessionId,
    pub(super) owner: Registration,
    pub(super) declaration: ring::digest::Digest,
    pub(super) installation: Installation,
    pub(super) scope: Scope,
    pub(super) call: ScriptCallGuard,
    pub(super) primary_access: Access,
    pub(super) extra_grants: Vec<(Access, Binding)>,
    pub(super) grants: PermissionGrant,
    pub(super) limits: Limits,
    pub(super) media_state: MediaStateStore,
    pub(super) ticket: Arc<Ticket>,
    pub(super) action: ScriptAction,
}

impl ScriptJob {
    pub(super) fn manifest_matches(&self, manifest: &Manifest) -> bool {
        manifest_fingerprint(manifest)
            .is_ok_and(|digest| digest.as_ref() == self.declaration.as_ref())
    }
}

#[must_use = "dropping the pending script job cancels it"]
pub struct ScriptPending<T> {
    recv: async_channel::Receiver<ScriptReceipt<T>>,
    cancel: CancelToken,
    received: bool,
}

impl<T> ScriptPending<T> {
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    pub async fn recv(mut self) -> ScriptReceipt<T> {
        let ready = self
            .recv
            .recv()
            .await
            .map_err(|_| ScriptRuntimeError::Host(ErrorCode::Internal))??;
        ready.check()?;
        self.received = true;
        Ok(ready)
    }

    pub fn recv_blocking(mut self) -> ScriptReceipt<T> {
        let ready = self
            .recv
            .recv_blocking()
            .map_err(|_| ScriptRuntimeError::Host(ErrorCode::Internal))??;
        ready.check()?;
        self.received = true;
        Ok(ready)
    }
}

impl<T> Drop for ScriptPending<T> {
    fn drop(&mut self) {
        if !self.received {
            self.cancel.cancel();
        }
    }
}

/// Validated script execution receipt. Carries no authority on its own: the
/// caller MUST re-present the live `ManifestIndex`, `Session`, `SelectedRelease`,
/// and `Scope` in `finish(...)` before any media state writes or host effects apply.
#[must_use]
pub struct ScriptReady<T> {
    pub(super) identity: SessionId,
    pub(super) owner: Registration,
    pub(super) selected: SelectedRelease,
    pub(super) trust: LocalTrust,
    pub(super) call: Call,
    pub(super) primary_access: Access,
    pub(super) extra_grants: Vec<(Access, Binding)>,
    pub(super) ticket: Arc<Ticket>,
    pub(super) callback_token: Option<ScriptSessionToken>,
    pub(super) viewer_input: Option<CancelToken>,
    pub(super) media_state: MediaStateStore,
    pub(super) execution: Option<ScriptExecution<T>>,
}

impl<T> ScriptReady<T> {
    fn check(&self) -> Result<(), ScriptRuntimeError> {
        self.ticket.check()?;
        trusted(&self.selected, &self.trust)?;
        if let Some(token) = &self.callback_token
            && !token.is_live()
        {
            return Err(ScriptError::Closed.into());
        }
        self.ticket.check()?;
        Ok(())
    }

    pub fn finish(
        self,
        index: &ManifestIndex,
        session: &mut Session,
        current: &SelectedRelease,
        scope: Scope,
    ) -> Result<T, ScriptRuntimeError> {
        if self.viewer_input.is_some() {
            return Err(ErrorCode::Denied.into());
        }
        self.apply(index, session, current, scope)
    }

    fn apply(
        mut self,
        index: &ManifestIndex,
        session: &mut Session,
        current: &SelectedRelease,
        scope: Scope,
    ) -> Result<T, ScriptRuntimeError> {
        if !self.identity.belongs_to(session) || !self.selected.same_selection(current) {
            session.cancel(&self.call);
            return Err(ErrorCode::StaleHandle.into());
        }
        if let Some(token) = &self.callback_token {
            if !token.is_live() {
                session.cancel(&self.call);
                return Err(ScriptError::Closed.into());
            }
            if !token.matches(session, current, scope) {
                session.cancel(&self.call);
                return Err(ErrorCode::StaleHandle.into());
            }
        }
        if let Err(err) = self.check() {
            session.cancel(&self.call);
            return Err(err);
        }
        if index.get(&self.owner).is_none() {
            if session.is_enabled(&self.owner) {
                session.disable();
            }
            return Err(ErrorCode::StaleHandle.into());
        }
        for (access, binding) in &self.extra_grants {
            if !session.holds(index, *access, binding) {
                session.cancel(&self.call);
                return Err(ErrorCode::Denied.into());
            }
        }
        let execution = self
            .execution
            .take()
            .ok_or(ScriptRuntimeError::Host(ErrorCode::StaleHandle))?;
        let ScriptExecution {
            value,
            plugin_id,
            media_key,
            media_writes,
        } = execution;
        let media_state = self.media_state.clone();
        let committed = session.execute(index, &self.call, scope, self.primary_access, || {
            if let Some(key) = media_key {
                media_state.apply_delta(&plugin_id, key, media_writes)?;
            }
            Ok::<T, ErrorCode>(value)
        })?;
        committed.map_err(ScriptRuntimeError::from)
    }
}

impl<T> Drop for ScriptReady<T> {
    fn drop(&mut self) {
        if self.execution.is_some() {
            self.call.cancel_token().cancel();
        }
    }
}

impl ScriptReady<ScriptViewerResult> {
    /// Revalidate the live selection, offer, and input before delivering a
    /// script viewer's structured [`ScriptViewerResult`].
    pub fn finish_viewer(
        self,
        index: &ManifestIndex,
        session: &mut Session,
        current: &SelectedRelease,
        offer: &Offer,
        input: &Input,
    ) -> Result<ScriptViewerResult, ScriptRuntimeError> {
        if !self
            .viewer_input
            .as_ref()
            .is_some_and(|token| token.same_token(input.token()))
            || offer.viewer().is_none()
            || !offer.current(index, current, input)
        {
            session.cancel(&self.call);
            return Err(ErrorCode::StaleHandle.into());
        }
        self.apply(index, session, current, input.scope())
    }
}

fn manifest_fingerprint(manifest: &Manifest) -> Result<ring::digest::Digest, ErrorCode> {
    let bytes =
        bounded_json::encode(manifest, MESSAGE_LIMIT).map_err(|_| ErrorCode::QuotaExceeded)?;
    Ok(ring::digest::digest(&ring::digest::SHA256, &bytes))
}

fn is_normal_window_scope(scope: Scope) -> bool {
    matches!(
        scope,
        Scope::Normal {
            profile,
            window,
            view,
            ..
        } if profile != 0 && window != 0 && view != 0
    )
}

fn is_script_command_capability(capability: Capability) -> bool {
    matches!(
        capability,
        Capability::Notifications
            | Capability::ReadState
            | Capability::Annotations
            | Capability::ControlPlayback
    )
}

fn is_script_panel_capability(capability: Capability) -> bool {
    matches!(
        capability,
        Capability::UiDockPanel
            | Capability::UiSidebar
            | Capability::UiModal
            | Capability::UiToolbar
    )
}

fn collect_grants(
    index: &ManifestIndex,
    session: &Session,
    owner: &Registration,
    primary: (Access, &Binding),
    extra_grants: &[(Access, Binding)],
    allow_primary: fn(Capability) -> bool,
) -> Result<PermissionGrant, ScriptRuntimeError> {
    let (primary_access, primary_binding) = primary;
    if primary_access.requester() != Requester::User
        || primary_access.is_outbound()
        || !allow_primary(primary_access.capability())
        || !session.is_enabled(owner)
        || !session.holds(index, primary_access, primary_binding)
    {
        return Err(ErrorCode::Denied.into());
    }
    let mut caps = vec![primary_access.capability()];
    for (access, binding) in extra_grants {
        if access.requester() != Requester::User
            || access.is_outbound()
            || access.capability() == Capability::ReadSelectedResource
            || !session.holds(index, *access, binding)
        {
            return Err(ErrorCode::Denied.into());
        }
        caps.push(access.capability());
    }
    Ok(PermissionGrant::from_capabilities(caps))
}

fn validate_panel_declaration(manifest: &Manifest, panel_id: &str, primary: Capability) -> bool {
    if !declares_script_panel(manifest, panel_id) {
        return false;
    }
    match primary {
        Capability::UiDockPanel => manifest.dock_panels.iter().any(|p| p.id == panel_id),
        Capability::UiSidebar | Capability::UiModal | Capability::UiToolbar => true,
        _ => false,
    }
}

impl Runner {
    /// Access the runner's per-`(plugin_id, window_id, load_gen)` temporary media state store.
    pub fn media_state(&self) -> &MediaStateStore {
        &self.media_state
    }

    /// Submit a verified `entry: "plugin.js"` command (`run(iris)` or `activate(context)`).
    pub fn submit_script_command(
        &mut self,
        index: &ManifestIndex,
        session: &mut Session,
        installation: Installation,
        request: ScriptCommandRequest<'_>,
    ) -> Result<ScriptPending<ScriptEffects>, ScriptRuntimeError> {
        let ScriptCommandRequest {
            owner,
            command_id,
            entry,
            scope,
            primary,
            extra_grants,
            deadline,
            limits,
        } = request;
        session.expire();
        if matches!(entry, Some(EntryExport::Panel | EntryExport::Open)) {
            return Err(ErrorCode::Unsupported.into());
        }
        if !is_normal_window_scope(scope) {
            return Err(ErrorCode::Denied.into());
        }
        let manifest = index.get(owner).ok_or(ErrorCode::StaleHandle)?;
        if PackageEntry::from_manifest(manifest) != Ok(PackageEntry::Script) {
            return Err(ErrorCode::Unsupported.into());
        }
        if !declares_script_command(manifest, command_id) {
            return Err(ErrorCode::Unsupported.into());
        }
        let grants = collect_grants(
            index,
            session,
            owner,
            primary,
            extra_grants,
            is_script_command_capability,
        )?;
        let declaration = manifest_fingerprint(manifest)?;
        let existing = self.route(index, session, &installation, owner)?;
        let deadline = Deadline::at(deadline).min_duration(MAX_TIME).instant();
        let call = session.begin(index, primary.1, scope, primary.0, deadline)?;
        let (send, recv) = async_channel::bounded(1);
        self.enqueue_script(
            session,
            owner.clone(),
            declaration,
            installation,
            scope,
            existing,
            call,
            primary.0,
            extra_grants.to_vec(),
            grants,
            limits,
            ScriptAction::Command { entry },
            ReplySlot::ScriptCommand(send),
            recv,
        )
    }

    /// Render a verified `entry: "plugin.js"` `panel(ui, context)` export on a live lane,
    /// returning validated semantic controls and a [`ScriptSessionToken`] for callbacks.
    pub fn submit_script_panel(
        &mut self,
        index: &ManifestIndex,
        session: &mut Session,
        installation: Installation,
        request: ScriptPanelRequest<'_>,
    ) -> Result<ScriptPending<ScriptPanelRender>, ScriptRuntimeError> {
        let ScriptPanelRequest {
            owner,
            panel_id,
            scope,
            primary,
            extra_grants,
            deadline,
            limits,
        } = request;
        session.expire();
        if !is_normal_window_scope(scope) {
            return Err(ErrorCode::Denied.into());
        }
        let manifest = index.get(owner).ok_or(ErrorCode::StaleHandle)?;
        if PackageEntry::from_manifest(manifest) != Ok(PackageEntry::Script) {
            return Err(ErrorCode::Unsupported.into());
        }
        if !validate_panel_declaration(manifest, panel_id, primary.0.capability()) {
            return Err(ErrorCode::Unsupported.into());
        }
        let grants = collect_grants(
            index,
            session,
            owner,
            primary,
            extra_grants,
            is_script_panel_capability,
        )?;
        let declaration = manifest_fingerprint(manifest)?;
        let existing = self.route(index, session, &installation, owner)?;
        let deadline = Deadline::at(deadline).min_duration(MAX_TIME).instant();
        let call = session.begin(index, primary.1, scope, primary.0, deadline)?;
        let (send, recv) = async_channel::bounded(1);
        self.enqueue_script(
            session,
            owner.clone(),
            declaration,
            installation,
            scope,
            existing,
            call,
            primary.0,
            extra_grants.to_vec(),
            grants,
            limits,
            ScriptAction::RenderPanel,
            ReplySlot::ScriptPanel(send),
            recv,
        )
    }

    /// Invoke a live callback minted by [`Self::submit_script_panel`], bound to the
    /// exact `(session_id, window_id, view_id, load_gen, release, render_generation)`.
    pub fn submit_script_callback(
        &mut self,
        index: &ManifestIndex,
        session: &mut Session,
        installation: Installation,
        request: ScriptCallbackRequest<'_>,
    ) -> Result<ScriptPending<ScriptEffects>, ScriptRuntimeError> {
        let ScriptCallbackRequest {
            owner,
            token,
            callback_id,
            scope,
            primary,
            extra_grants,
            deadline,
            limits,
        } = request;
        session.expire();
        if !token.is_live() {
            return Err(ScriptError::Closed.into());
        }
        if !token.matches(session, &installation.1, scope) {
            return Err(ErrorCode::StaleHandle.into());
        }
        let manifest = index.get(owner).ok_or(ErrorCode::StaleHandle)?;
        if PackageEntry::from_manifest(manifest) != Ok(PackageEntry::Script) {
            return Err(ErrorCode::Unsupported.into());
        }
        let grants = collect_grants(
            index,
            session,
            owner,
            primary,
            extra_grants,
            is_script_panel_capability,
        )?;
        let declaration = manifest_fingerprint(manifest)?;
        // Callbacks MUST target the existing live lane; never spawn a fresh instance.
        let Some(existing) = self.route(index, session, &installation, owner)? else {
            return Err(ScriptError::Closed.into());
        };
        let deadline = Deadline::at(deadline).min_duration(MAX_TIME).instant();
        let call = session.begin(index, primary.1, scope, primary.0, deadline)?;
        let (send, recv) = async_channel::bounded(1);
        self.enqueue_script(
            session,
            owner.clone(),
            declaration,
            installation,
            scope,
            Some(existing),
            call,
            primary.0,
            extra_grants.to_vec(),
            grants,
            limits,
            ScriptAction::InvokeCallback {
                token: token.clone(),
                callback_id,
            },
            ReplySlot::ScriptCommand(send),
            recv,
        )
    }

    /// Submit a verified `entry: "plugin.js"` viewer (`open(view)`) on a single-use
    /// authorized resource selection, returning structured [`ScriptViewerResult`].
    pub fn submit_script_viewer<F>(
        &mut self,
        index: &ManifestIndex,
        session: &mut Session,
        installation: Installation,
        request: ViewerRequest<'_, F>,
        limits: Limits,
    ) -> Result<ScriptPending<ScriptViewerResult>, ScriptRuntimeError>
    where
        F: FnMut(u64, usize) -> Result<Vec<u8>, ReadError> + Send + 'static,
    {
        let ViewerRequest {
            offer,
            input,
            binding,
            extension,
            locator,
            read,
        } = request;
        session.expire();
        let spec = offer.viewer().ok_or(ErrorCode::Unsupported)?;
        let manifest = index.get(offer.owner()).ok_or(ErrorCode::StaleHandle)?;
        if PackageEntry::from_manifest(manifest) != Ok(PackageEntry::Script)
            || !supports_viewer(manifest)
        {
            return Err(ErrorCode::Unsupported.into());
        }
        if !offer.current(index, &installation.1, input)
            || !matches!(input.scope(), Scope::Normal { profile, window, view, .. }
                if profile == input.identity().profile && window != 0 && view != 0)
            || !session.is_enabled(offer.owner())
            || !session.holds(index, offer.access(), binding)
        {
            return Err(ErrorCode::Denied.into());
        }
        if input.size() == 0
            || input.size() < spec.prefix_len() as u64
            || (spec.prefix_len() == 0 && !spec.matches(extension.as_deref(), &[]))
        {
            return Err(ErrorCode::Unsupported.into());
        }
        let declaration = manifest_fingerprint(manifest)?;
        let existing = self.route(index, session, &installation, offer.owner())?;
        let deadline = Deadline::at(input.expires())
            .min_duration(MAX_TIME)
            .instant();
        let reader = ScriptViewerReader::new(
            input.size(),
            deadline,
            extension,
            locator,
            spec.clone(),
            Box::new(read),
        )?;
        let call = session.begin(index, binding, input.scope(), offer.access(), deadline)?;
        if input.token().link(call.cancel_token()).is_err() {
            session.cancel(&call);
            return Err(ErrorCode::Cancelled.into());
        }
        let grants = PermissionGrant::from_capabilities([Capability::ReadSelectedResource]);
        let (send, recv) = async_channel::bounded(1);
        self.enqueue_script(
            session,
            offer.owner().clone(),
            declaration,
            installation,
            input.scope(),
            existing,
            call,
            offer.access(),
            Vec::new(),
            grants,
            limits,
            ScriptAction::Viewer {
                reader,
                input_token: input.token().clone(),
            },
            ReplySlot::ScriptViewer(send),
            recv,
        )
    }

    /// Immediately close a live script panel/session, cancelling in-flight execution
    /// and calling `ScriptInstance::close()` on its lane.
    pub fn close_script_session(&mut self, token: &ScriptSessionToken) {
        token.close_now();
        for lane in &self.lanes {
            if lane.matches_worker(token.worker()) {
                lane.stop();
            }
        }
        self.lanes.retain(|lane| !lane.finished());
    }

    /// Close all lanes and clear all temporary media state for `window_id`,
    /// leaving sibling windows completely unaffected.
    pub fn close_window(&mut self, window_id: u64) {
        for lane in &self.lanes {
            if lane.matches_window(window_id) {
                lane.stop();
            }
        }
        self.media_state.clear_window(window_id);
        self.lanes.retain(|lane| !lane.finished());
    }

    /// Immediately terminate all active lanes and clear media state for a disabled,
    /// uninstalled, or revoked plugin ID across all windows.
    pub fn revoke_plugin(&mut self, plugin_id: &str) {
        for lane in &self.lanes {
            if lane.matches_plugin(plugin_id) {
                lane.stop();
            }
        }
        self.media_state.clear_plugin(plugin_id);
        self.lanes.retain(|lane| !lane.finished());
    }

    /// Clear older load-generation media state when `window_id` switches or reopens media.
    pub fn advance_media_load(&mut self, window_id: u64, new_load_gen: u64) {
        self.media_state.advance_load(window_id, new_load_gen);
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_script<T>(
        &mut self,
        session: &Session,
        owner: Registration,
        declaration: ring::digest::Digest,
        installation: Installation,
        scope: Scope,
        existing: Option<lane::Reservation>,
        call: Call,
        primary_access: Access,
        extra_grants: Vec<(Access, Binding)>,
        grants: PermissionGrant,
        limits: Limits,
        action: ScriptAction,
        reply: ReplySlot,
        recv: async_channel::Receiver<ScriptReceipt<T>>,
    ) -> Result<ScriptPending<T>, ScriptRuntimeError> {
        let identity = session.identity();
        let worker = call.worker().clone();
        let cancel = call.cancel_token().clone();
        let deadline = call.deadline();
        let mut guard = ScriptCallGuard::new(call);
        let window_id = match scope {
            Scope::Normal { window, .. } => window,
            _ => 0,
        };
        let slot = match existing {
            Some(slot) => slot,
            None => {
                let lane = lane::Lane::start(
                    identity.clone(),
                    installation.1.clone(),
                    window_id,
                    worker.clone(),
                )?;
                let slot = lane.reserve(session, &installation.1)?;
                self.lanes.push(lane);
                slot.ok_or(ErrorCode::Cancelled)?
            }
        };
        guard.assigned();
        let ticket = Arc::new(Ticket {
            deadline,
            worker,
            cancel: cancel.clone(),
            returned: AtomicBool::new(false),
            send: Mutex::new(Some(reply)),
        });
        slot.push(Job::Script(Box::new(ScriptJob {
            identity,
            owner,
            declaration,
            installation,
            scope,
            call: guard,
            primary_access,
            extra_grants,
            grants,
            limits,
            media_state: self.media_state.clone(),
            ticket,
            action,
        })))?;
        Ok(ScriptPending {
            recv,
            cancel,
            received: false,
        })
    }
}
