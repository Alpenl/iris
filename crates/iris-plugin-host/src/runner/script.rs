//! Sandboxed script command, panel, interactive callback, and viewer submission
//! on the existing `Runner` / `Lane` worker pool (`ThreadRole::PluginPoolWorker`).

use super::{
    Installation, Job, MAX_TIME, ReplySlot, Runner, Ticket, lane, trusted,
    viewer::validate_viewer_request,
};
use crate::{
    Capability,
    catalog::{
        LocalTrust,
        viewers::{Input, Offer},
    },
    grants::{Access, Binding, Requester, Scope},
    install::{InstalledPackage, SelectedRelease},
    manifest::{Manifest, ManifestIndex, PackageEntry, Registration, supports_viewer},
    runner::ViewerRequest,
    runtime::{declares_script_command, declares_script_panel},
    script::{
        CallbackId, EntryExport, Limits, MediaStateKey, MediaStateStore, PermissionGrant,
        ScriptEffects, ScriptError, ScriptExecution, ScriptPanelRender, ScriptRuntimeError,
        ScriptSessionToken, ScriptViewerReader, ScriptViewerResult,
    },
    session::{Call, Session, SessionId},
    webdav::{SourceInput, SourceOutput, declares_provider},
};
use iris_api::v2::ErrorCode;
use iris_base::rt::{CancelToken, Deadline};
use iris_core::resource::ReadError;
use std::{sync::Arc, time::Instant};

pub(super) type ScriptReceipt<T> = Result<ScriptReady<T>, ScriptRuntimeError>;
type WrapReply<T> = fn(async_channel::Sender<ScriptReceipt<T>>) -> ReplySlot;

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

/// Only opaque directory metadata reaches the guest. Network and account
/// permissions stay with the host's independently reviewed transport.
pub struct ScriptSourceRequest<'a> {
    pub owner: &'a Registration,
    pub command_id: &'a str,
    pub scope: Scope,
    pub primary: (Access, &'a Binding),
    pub deadline: Instant,
    pub input: SourceInput,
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
    Source(SourceInput),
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

fn cancel_unassigned_call(call: &Call, assigned: bool) {
    call.cancel_token().cancel();
    if call.starts_worker() && !assigned {
        call.worker().cancel();
    }
}

pub(super) struct ScriptJob {
    pub(super) identity: SessionId,
    pub(super) owner: Registration,
    pub(super) declaration: [u8; 32],
    pub(super) installation: Installation,
    pub(super) scope: Scope,
    pub(super) call: Call,
    pub(super) dispatched: bool,
    pub(super) primary_access: Access,
    pub(super) extra_grants: Vec<(Access, Binding)>,
    pub(super) grants: PermissionGrant,
    pub(super) limits: Limits,
    pub(super) media_state: MediaStateStore,
    pub(super) ticket: Arc<Ticket>,
    pub(super) action: ScriptAction,
}

impl ScriptJob {
    pub(super) fn manifest_matches(&self, package: &InstalledPackage) -> bool {
        package
            .manifest_fingerprint()
            .is_ok_and(|digest| digest == self.declaration)
    }
}

impl Drop for ScriptJob {
    fn drop(&mut self) {
        if !self.dispatched {
            cancel_unassigned_call(&self.call, true);
        }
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

    fn finish_recv(
        &mut self,
        res: Result<ScriptReceipt<T>, async_channel::RecvError>,
    ) -> ScriptReceipt<T> {
        let ready = res.map_err(|_| ScriptRuntimeError::Host(ErrorCode::Internal))??;
        ready.check()?;
        self.received = true;
        Ok(ready)
    }

    pub async fn recv(mut self) -> ScriptReceipt<T> {
        let res = self.recv.recv().await;
        self.finish_recv(res)
    }

    pub fn recv_blocking(mut self) -> ScriptReceipt<T> {
        let res = self.recv.recv_blocking();
        self.finish_recv(res)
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
        if self.callback_token.as_ref().is_some_and(|t| !t.is_live()) {
            return Err(ScriptError::Closed.into());
        }
        self.ticket.check().map_err(Into::into)
    }

    pub fn finish(
        self,
        index: &ManifestIndex,
        session: &mut Session,
        current: &SelectedRelease,
        scope: Scope,
    ) -> Result<T, ScriptRuntimeError> {
        if self.viewer_input.is_some() {
            session.cancel(&self.call);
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
        let valid = (|| -> Result<(), ScriptRuntimeError> {
            if !self.identity.belongs_to(session) || !self.selected.same_selection(current) {
                return Err(ErrorCode::StaleHandle.into());
            }
            if let Some(token) = &self.callback_token {
                if !token.is_live() {
                    return Err(ScriptError::Closed.into());
                }
                if !token.matches(session, current, scope) {
                    return Err(ErrorCode::StaleHandle.into());
                }
            }
            if index.get(&self.owner).is_none() {
                if session.is_enabled(&self.owner) {
                    session.disable();
                }
                return Err(ErrorCode::StaleHandle.into());
            }
            if !self
                .extra_grants
                .iter()
                .all(|(a, b)| session.holds(index, *a, b))
            {
                return Err(ErrorCode::Denied.into());
            }
            self.check()?;
            Ok(())
        })();
        if let Err(err) = valid {
            session.cancel(&self.call);
            return Err(err);
        }
        let ScriptExecution {
            value,
            plugin_id,
            media_key,
            media_writes,
        } = self
            .execution
            .take()
            .ok_or(ScriptRuntimeError::Host(ErrorCode::StaleHandle))?;
        let media_state = self.media_state.clone();
        session
            .execute(index, &self.call, scope, self.primary_access, || {
                if let Some(key) = media_key {
                    media_state.apply_delta(&plugin_id, key, media_writes)?;
                }
                Ok::<T, ErrorCode>(value)
            })?
            .map_err(ScriptRuntimeError::from)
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
            .is_some_and(|t| t.same_token(input.token()))
            || offer.viewer().is_none()
            || !offer.current(index, current, input)
        {
            session.cancel(&self.call);
            return Err(ErrorCode::StaleHandle.into());
        }
        self.apply(index, session, current, input.scope())
    }
}

fn is_normal_window_scope(scope: Scope) -> bool {
    matches!(scope, Scope::Normal { profile, window, view, .. } if profile != 0 && window != 0 && view != 0)
}

fn is_script_command_capability(cap: Capability) -> bool {
    matches!(
        cap,
        Capability::Notifications
            | Capability::ReadState
            | Capability::Annotations
            | Capability::ControlPlayback
    )
}

fn is_script_panel_capability(cap: Capability) -> bool {
    matches!(
        cap,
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
    (primary_access, primary_binding): (Access, &Binding),
    extra_grants: &[(Access, Binding)],
    allow_primary: fn(Capability) -> bool,
) -> Result<PermissionGrant, ScriptRuntimeError> {
    let valid_user_grant = |a: Access, b: &Binding| {
        a.requester() == Requester::User && !a.is_outbound() && session.holds(index, a, b)
    };
    if !session.is_enabled(owner)
        || !allow_primary(primary_access.capability())
        || !valid_user_grant(primary_access, primary_binding)
    {
        return Err(ErrorCode::Denied.into());
    }
    let mut caps = Vec::with_capacity(1 + extra_grants.len());
    caps.push(primary_access.capability());
    for (access, binding) in extra_grants {
        if access.capability() == Capability::ReadSelectedResource
            || !valid_user_grant(*access, binding)
        {
            return Err(ErrorCode::Denied.into());
        }
        caps.push(access.capability());
    }
    Ok(PermissionGrant::from_capabilities(caps))
}

fn validate_panel_declaration(manifest: &Manifest, panel_id: &str, primary: Capability) -> bool {
    declares_script_panel(manifest, panel_id)
        && match primary {
            Capability::UiDockPanel => manifest.dock_panels.iter().any(|p| p.id == panel_id),
            Capability::UiSidebar | Capability::UiModal | Capability::UiToolbar => true,
            _ => false,
        }
}

struct ScriptCallArgs<'a> {
    owner: &'a Registration,
    scope: Scope,
    primary: (Access, &'a Binding),
    extra_grants: &'a [(Access, Binding)],
    deadline: Instant,
    limits: Limits,
}

macro_rules! call_args {
    ($req:expr) => {
        ScriptCallArgs {
            owner: $req.owner,
            scope: $req.scope,
            primary: $req.primary,
            extra_grants: $req.extra_grants,
            deadline: $req.deadline,
            limits: $req.limits,
        }
    };
}

impl Runner {
    /// Access the runner's per-`(plugin_id, window_id, load_gen)` temporary media state store.
    pub fn media_state(&self) -> &MediaStateStore {
        &self.media_state
    }

    fn submit_script_action<T>(
        &mut self,
        (index, session, installation): (&ManifestIndex, &mut Session, Installation),
        args: ScriptCallArgs<'_>,
        (allow_primary, require_existing): (fn(Capability) -> bool, bool),
        check_manifest: impl FnOnce(&Manifest) -> bool,
        action: ScriptAction,
        wrap_reply: WrapReply<T>,
    ) -> Result<ScriptPending<T>, ScriptRuntimeError> {
        let (manifest, declaration) = index
            .get_with_fingerprint(args.owner)
            .ok_or(ErrorCode::StaleHandle)?;
        if PackageEntry::from_manifest(manifest) != Ok(PackageEntry::Script)
            || !check_manifest(manifest)
        {
            return Err(ErrorCode::Unsupported.into());
        }
        let grants = collect_grants(
            index,
            session,
            args.owner,
            args.primary,
            args.extra_grants,
            allow_primary,
        )?;
        let declaration = declaration?;
        let existing = self.route(index, session, &installation, args.owner)?;
        if require_existing && existing.is_none() {
            return Err(ScriptError::Closed.into());
        }
        let call = session.begin_with_grants(
            index,
            args.primary.1,
            args.extra_grants,
            args.scope,
            args.primary.0,
            Deadline::at(args.deadline).min_duration(MAX_TIME).instant(),
        )?;
        self.enqueue_script(
            (session, installation, existing, call),
            (args, declaration, grants),
            action,
            wrap_reply,
        )
    }

    /// Submit a verified `entry: "plugin.js"` command (`run(iris)` or `activate(context)`).
    pub fn submit_script_command(
        &mut self,
        index: &ManifestIndex,
        session: &mut Session,
        installation: Installation,
        request: ScriptCommandRequest<'_>,
    ) -> Result<ScriptPending<ScriptEffects>, ScriptRuntimeError> {
        session.expire();
        if matches!(
            request.entry,
            Some(EntryExport::Panel | EntryExport::Open | EntryExport::Browse)
        ) {
            return Err(ErrorCode::Unsupported.into());
        }
        if !is_normal_window_scope(request.scope) {
            return Err(ErrorCode::Denied.into());
        }
        self.submit_script_action(
            (index, session, installation),
            call_args!(request),
            (is_script_command_capability, false),
            |m| declares_script_command(m, request.command_id),
            ScriptAction::Command {
                entry: request.entry,
            },
            ReplySlot::ScriptCommand,
        )
    }

    pub fn submit_script_source(
        &mut self,
        index: &ManifestIndex,
        session: &mut Session,
        installation: Installation,
        request: ScriptSourceRequest<'_>,
    ) -> Result<ScriptPending<SourceOutput>, ScriptRuntimeError> {
        session.expire();
        let access = request.primary.0;
        if !is_normal_window_scope(request.scope)
            || !matches!(request.scope, Scope::Normal { media: 0, .. })
            || access.source().is_none_or(|(source, _)| source == 0)
            || access.revision() == 0
            || access.resource() == 0
        {
            return Err(ErrorCode::Denied.into());
        }
        self.submit_script_action(
            (index, session, installation),
            ScriptCallArgs {
                owner: request.owner,
                scope: request.scope,
                primary: request.primary,
                extra_grants: &[],
                deadline: request.deadline,
                limits: Limits::default(),
            },
            (|cap| cap == Capability::MediaSource, false),
            |m| {
                declares_provider(m)
                    && m.source_provider
                        .as_ref()
                        .is_some_and(|p| p.add_command_id == request.command_id)
            },
            ScriptAction::Source(request.input),
            ReplySlot::ScriptSource,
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
        session.expire();
        if !is_normal_window_scope(request.scope) {
            return Err(ErrorCode::Denied.into());
        }
        let primary_cap = request.primary.0.capability();
        self.submit_script_action(
            (index, session, installation),
            call_args!(request),
            (is_script_panel_capability, false),
            |m| validate_panel_declaration(m, request.panel_id, primary_cap),
            ScriptAction::RenderPanel,
            ReplySlot::ScriptPanel,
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
        session.expire();
        if !request.token.is_live() {
            return Err(ScriptError::Closed.into());
        }
        if !request
            .token
            .matches(session, &installation.1, request.scope)
        {
            return Err(ErrorCode::StaleHandle.into());
        }
        self.submit_script_action(
            (index, session, installation),
            call_args!(request),
            (is_script_panel_capability, true),
            |_| true,
            ScriptAction::InvokeCallback {
                token: request.token.clone(),
                callback_id: request.callback_id,
            },
            ReplySlot::ScriptCommand,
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
        let (spec, manifest) = validate_viewer_request(
            index,
            session,
            &installation.1,
            offer,
            input,
            binding,
            extension.as_deref(),
        )?;
        if PackageEntry::from_manifest(manifest) != Ok(PackageEntry::Script)
            || !supports_viewer(manifest)
        {
            return Err(ErrorCode::Unsupported.into());
        }
        let declaration = index
            .get_with_fingerprint(offer.owner())
            .ok_or(ErrorCode::StaleHandle)?
            .1?;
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
        let args = ScriptCallArgs {
            owner: offer.owner(),
            scope: input.scope(),
            primary: (offer.access(), binding),
            extra_grants: &[],
            deadline,
            limits,
        };
        self.enqueue_script(
            (session, installation, existing, call),
            (
                args,
                declaration,
                PermissionGrant::from_capabilities([Capability::ReadSelectedResource]),
            ),
            ScriptAction::Viewer {
                reader,
                input_token: input.token().clone(),
            },
            ReplySlot::ScriptViewer,
        )
    }

    fn stop_lanes(&mut self, pred: impl Fn(&lane::Lane) -> bool) {
        for lane in &self.lanes {
            if pred(lane) {
                lane.stop();
            }
        }
        self.reap_lanes();
    }

    /// Immediately close a live script panel/session, cancelling in-flight execution,
    /// calling `ScriptInstance::close()` on its lane, and clearing that session's
    /// `(plugin_id, window_id, load_gen)` temporary media state.
    pub fn close_script_session(&mut self, token: &ScriptSessionToken) {
        token.close_now();
        self.media_state.clear_plugin_load(
            token.release_id(),
            MediaStateKey::new(token.window_id(), token.load_gen()),
        );
        self.stop_lanes(|lane| lane.matches_worker(token.worker()));
    }

    /// Close all lanes and clear all temporary media state for `window_id`,
    /// leaving sibling windows completely unaffected.
    pub fn close_window(&mut self, window_id: u64) {
        self.media_state.clear_window(window_id);
        self.stop_lanes(|lane| lane.matches_window(window_id));
    }

    /// Immediately terminate all active lanes and clear media state for a disabled,
    /// uninstalled, or revoked plugin ID across all windows.
    pub fn revoke_plugin(&mut self, plugin_id: &str) {
        self.media_state.clear_plugin(plugin_id);
        self.stop_lanes(|lane| lane.matches_plugin(plugin_id));
    }

    /// Clear older load-generation media state when `window_id` switches or reopens media.
    pub fn advance_media_load(&mut self, window_id: u64, new_load_gen: u64) {
        self.media_state.advance_load(window_id, new_load_gen);
    }

    fn enqueue_script<T>(
        &mut self,
        (session, installation, existing, call): (
            &Session,
            Installation,
            Option<lane::Reservation>,
            Call,
        ),
        (args, declaration, grants): (ScriptCallArgs<'_>, [u8; 32], PermissionGrant),
        action: ScriptAction,
        wrap_reply: WrapReply<T>,
    ) -> Result<ScriptPending<T>, ScriptRuntimeError> {
        let (worker, cancel, deadline) = (
            call.worker().clone(),
            call.cancel_token().clone(),
            call.deadline(),
        );
        let slot = match self.acquire_slot(session, &installation.1, args.scope, &worker, existing)
        {
            Ok(slot) => slot,
            Err(err) => {
                cancel_unassigned_call(&call, false);
                return Err(err.into());
            }
        };
        let (send, recv) = async_channel::bounded(1);
        let ticket = Ticket::new(deadline, worker, cancel.clone(), wrap_reply(send));
        slot.push(Job::Script(Box::new(ScriptJob {
            identity: session.identity(),
            owner: args.owner.clone(),
            declaration,
            installation,
            scope: args.scope,
            call,
            dispatched: false,
            primary_access: args.primary.0,
            extra_grants: args.extra_grants.to_vec(),
            grants,
            limits: args.limits,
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
