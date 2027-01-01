//! Host side of one lazy control instance. No package lookup, executable
//! discovery, process creation or engine initialization happens on enable.
//! The trusted adapter supplies a transport only after checking its installation.
mod chunks;
mod events;
mod overlay;
pub use chunks::{ChunkMode, Chunks};
pub use events::Subscription;
pub use iris_api::QueueOrder;
pub use iris_api::v2::{MESSAGE_LIMIT, source::PlaybackSnapshot};

use crate::{
    grants::{Access, Binding, Requester, Scope},
    manifest::{Manifest, ManifestIndex, PackageEntry, Registration, supports_viewer},
    session::{Call, Session},
};
use iris_api::v2::{COMMAND_LIMIT, Capability, ErrorCode, HostCommand, HostEvent, Reply};
use iris_base::{bounded_json, rt::CancelToken, text::has_control_or_bidi};
use std::{collections::BTreeSet, time::Instant};

pub const PHOTO_COMPARE: &str = "photo_compare";

fn is_non_settings_script(manifest: &Manifest, id: &str) -> bool {
    PackageEntry::from_manifest(manifest) == Ok(PackageEntry::Script)
        && manifest.settings_command_id.as_deref() != Some(id)
}

/// A static match in an already validated manifest. Neither a panel nor its
/// subscription alone is a command, and a match confers no authority.
pub fn declares_panel(manifest: &Manifest, id: &str) -> bool {
    manifest.entry.as_deref() == Some("plugin.wasm")
        && manifest.supports_documents()
        && manifest.settings_command_id.as_deref() != Some(id)
        && manifest.permissions.contains(&Capability::UiDockPanel)
        && manifest.subscribe_events.iter().any(|e| e == "dock_panel")
        && manifest.commands.iter().any(|c| c.id == id)
        && manifest.dock_panels.iter().any(|p| p.id == id)
}

/// Opening a settings surface is never an instruction to draw over media.
pub fn declares_overlay(manifest: &Manifest, id: &str) -> bool {
    PackageEntry::from_manifest(manifest) == Ok(PackageEntry::Wasm)
        && manifest.settings_command_id.as_deref() != Some(id)
        && manifest.permissions.contains(&Capability::UiOverlay)
        && manifest.commands.iter().any(|c| c.id == id)
}

pub fn declares_script_command(manifest: &Manifest, id: &str) -> bool {
    is_non_settings_script(manifest, id)
        && manifest
            .source_provider
            .as_ref()
            .is_none_or(|p| p.add_command_id != id)
        && manifest.commands.iter().any(|c| c.id == id)
}

pub fn declares_script_panel(manifest: &Manifest, id: &str) -> bool {
    is_non_settings_script(manifest, id)
        && iris_api::is_valid_id(id)
        && ((manifest.permissions.contains(&Capability::UiDockPanel)
            && manifest.subscribe_events.iter().any(|e| e == "dock_panel")
            && manifest.dock_panels.iter().any(|p| p.id == id))
            || manifest.permissions.iter().any(|c| {
                matches!(
                    c,
                    Capability::UiSidebar | Capability::UiModal | Capability::UiToolbar
                )
            }))
}

pub(crate) fn panel_requested(
    authority: Capability,
    command: Option<&str>,
    commands: &[HostCommand],
) -> bool {
    match (authority, command, commands) {
        (Capability::UiDockPanel, Some(id), [HostCommand::OpenDockPanel { panel_id }]) => {
            panel_id == id
        }
        (Capability::UiModal, Some(PHOTO_COMPARE), [HostCommand::OpenModal { modal }]) => {
            modal.id == PHOTO_COMPARE
                && !modal.title.trim().is_empty()
                && modal.title.chars().count() <= 80
                && !has_control_or_bidi(&modal.title)
                && modal.subtitle.is_none()
                && modal.widgets.is_empty()
                && modal.submit_label.is_none()
                && modal.cancel_label.is_none()
                && modal.secondary_actions.is_empty()
                && modal.status.is_none()
                && modal.timer.is_none()
                && modal.width.is_none()
                && modal.max_height.is_none()
                && !modal.hide_footer
        }
        _ => false,
    }
}

/// This scope and registration never come from a worker. Session remains the
/// sole authority for grants, generations, pending calls and worker liveness.
pub struct Runtime {
    registration: Registration,
    scope: Scope,
    session: Session,
    feed: Option<events::Feed>,
}

impl Runtime {
    pub fn enabled(registration: Registration, scope: Scope) -> Self {
        Self {
            session: Session::enabled(registration.clone(), scope),
            registration,
            scope,
            feed: None,
        }
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn registration(&self) -> &Registration {
        &self.registration
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    pub fn bind(&mut self, index: &ManifestIndex, access: Access) -> Result<Binding, ErrorCode> {
        self.expire(index);
        self.session.bind(index, access)
    }

    pub fn with_session<R>(
        &mut self,
        index: &ManifestIndex,
        f: impl FnOnce(&mut Session) -> R,
    ) -> R {
        self.expire(index);
        let output = f(&mut self.session);
        self.prune();
        output
    }

    pub fn grant(
        &mut self,
        index: &ManifestIndex,
        approver: Requester,
        access: Access,
        expires: Instant,
    ) -> Result<Binding, ErrorCode> {
        self.session.grant(index, approver, access, expires)?;
        self.prune();
        self.session.bind(index, access)
    }

    pub fn revoke(&mut self, capability: Capability) {
        self.session.revoke(capability);
        self.prune();
    }

    pub fn expire(&mut self, index: &ManifestIndex) {
        if index.get(&self.registration).is_none() {
            self.disable();
        } else {
            self.prune();
        }
    }

    fn prune(&mut self) {
        self.session.expire();
        if self.feed.as_ref().is_some_and(|feed| !feed.live()) {
            self.feed = None;
        }
    }

    pub fn reload(&mut self, scope: Scope) {
        self.session.reload(scope);
        self.scope = scope;
        self.feed = None;
    }

    pub fn disable(&mut self) {
        self.session.disable();
        self.feed = None;
    }

    pub fn fault(&mut self, worker: &CancelToken) -> bool {
        let stopped = self.session.fault(worker);
        if stopped {
            self.feed = None;
        }
        stopped
    }

    pub fn command(
        &mut self,
        index: &ManifestIndex,
        id: &str,
        binding: &Binding,
        current: Scope,
        actual: Access,
        deadline: Instant,
    ) -> Result<Invocation, ErrorCode> {
        self.expire(index);
        if matches!(
            actual.capability,
            Capability::UiModal | Capability::UiDockPanel | Capability::UiOverlay
        ) {
            return Err(ErrorCode::Denied);
        }
        Invocation::begin(
            &mut self.session,
            index,
            (&self.registration, id),
            binding,
            current,
            actual,
            deadline,
        )
    }

    pub fn finish<T>(
        &mut self,
        index: &ManifestIndex,
        result: Completion,
        current: Scope,
        actual: Access,
        apply: impl FnOnce(&[HostCommand]) -> T,
    ) -> Result<T, ErrorCode> {
        let applied = result.finish(index, &mut self.session, current, actual, apply);
        self.prune();
        applied
    }
}

pub struct Invocation {
    registration: Registration,
    scope: Scope,
    declaration: [u8; 32],
    binding: Binding,
    call: Call,
    command: Option<String>,
    capability: Capability,
    assigned: bool,
    dispatched: bool,
    opened_chunks: bool,
}

impl Invocation {
    fn start(
        session: &mut Session,
        index: &ManifestIndex,
        (owner, command): (&Registration, Option<String>),
        (binding, current, actual): (&Binding, Scope, Access),
        deadline: Instant,
        declaration: [u8; 32],
    ) -> Result<Self, ErrorCode> {
        let call = session.begin(index, binding, current, actual, deadline)?;
        Ok(Self {
            registration: owner.clone(),
            scope: current,
            declaration,
            binding: binding.clone(),
            call,
            command,
            capability: actual.capability,
            assigned: false,
            dispatched: false,
            opened_chunks: false,
        })
    }

    pub(crate) fn begin(
        session: &mut Session,
        index: &ManifestIndex,
        (registration, id): (&Registration, &str),
        binding: &Binding,
        current: Scope,
        actual: Access,
        deadline: Instant,
    ) -> Result<Self, ErrorCode> {
        if actual.requester != Requester::User || !session.is_enabled(registration) {
            return Err(ErrorCode::Denied);
        }
        let (manifest, declaration) = index
            .get_with_fingerprint(registration)
            .ok_or(ErrorCode::StaleHandle)?;
        let allowed = matches!(
            actual.capability,
            Capability::ReadState | Capability::Notifications | Capability::MediaEnhance
        ) || (actual.capability == Capability::UiModal && id == PHOTO_COMPARE)
            || (actual.capability == Capability::UiOverlay && declares_overlay(manifest, id))
            || (actual.capability == Capability::UiDockPanel && declares_panel(manifest, id));
        if !allowed {
            return Err(ErrorCode::Denied);
        }
        let cmd = manifest
            .commands
            .iter()
            .find(|c| c.id == id)
            .ok_or(ErrorCode::Unsupported)?;
        Self::start(
            session,
            index,
            (registration, Some(cmd.id.clone())),
            (binding, current, actual),
            deadline,
            declaration?,
        )
    }

    pub(crate) fn begin_viewer(
        session: &mut Session,
        index: &ManifestIndex,
        owner: &Registration,
        binding: &Binding,
        current: Scope,
        actual: Access,
        deadline: Instant,
    ) -> Result<Self, ErrorCode> {
        let (manifest, declaration) = index
            .get_with_fingerprint(owner)
            .ok_or(ErrorCode::StaleHandle)?;
        if !supports_viewer(manifest)
            || !session.is_enabled(owner)
            || actual.capability != Capability::ReadSelectedResource
            || actual.requester != Requester::User
        {
            return Err(ErrorCode::Denied);
        }
        Self::start(
            session,
            index,
            (owner, None),
            (binding, current, actual),
            deadline,
            declaration?,
        )
    }

    pub(crate) fn assigned(&mut self) {
        self.assigned = true;
    }

    pub(crate) fn binding(&self) -> &Binding {
        &self.binding
    }

    pub(crate) fn registration(&self) -> &Registration {
        &self.registration
    }

    pub(crate) fn scope(&self) -> Scope {
        self.scope
    }

    pub(crate) fn capability(&self) -> Capability {
        self.capability
    }

    pub(crate) fn command_id(&self) -> Option<&str> {
        self.command.as_deref()
    }

    pub(crate) fn manifest_matches(&self, package: &crate::install::InstalledPackage) -> bool {
        package
            .manifest_fingerprint()
            .is_ok_and(|digest| digest == self.declaration)
    }

    pub fn call(&self) -> &Call {
        &self.call
    }

    pub fn check(&self) -> Result<(), ErrorCode> {
        self.call.check_live()
    }

    pub fn exchange(
        self,
        transport: impl FnOnce(&mut Self, HostEvent<()>) -> Result<Vec<u8>, ErrorCode>,
    ) -> Completion {
        self.dispatch(|job| {
            let id = job.command.clone().ok_or(ErrorCode::Denied)?;
            transport(job, HostEvent::Command { id, snapshot: None })
        })
    }

    pub(crate) fn exchange_viewer(
        self,
        transport: impl FnOnce(&Self) -> Result<Vec<u8>, ErrorCode>,
    ) -> Completion {
        self.dispatch(|job| {
            if job.command.is_some() || job.capability != Capability::ReadSelectedResource {
                return Err(ErrorCode::Denied);
            }
            transport(job)
        })
    }

    fn dispatch(
        mut self,
        transport: impl FnOnce(&mut Self) -> Result<Vec<u8>, ErrorCode>,
    ) -> Completion {
        let response = self.check().and_then(|()| {
            self.dispatched = true;
            let bytes = transport(&mut self);
            self.check().and(bytes)
        });
        let transport_fault = self.dispatched
            && matches!(
                &response,
                Err(ErrorCode::Timeout
                    | ErrorCode::IoError
                    | ErrorCode::Internal
                    | ErrorCode::QuotaExceeded)
            );
        let reply = response.and_then(|bytes| decode(&bytes, self.capability, self.command_id()));
        Completion {
            invocation: self,
            reply,
            transport_fault,
        }
    }
}

impl Drop for Invocation {
    fn drop(&mut self) {
        self.call.cancel_token().cancel();
        if self.call.starts_worker() && !self.assigned && !self.dispatched {
            self.call.worker().cancel();
        }
    }
}

pub struct Completion {
    invocation: Invocation,
    reply: Result<Vec<HostCommand>, ErrorCode>,
    transport_fault: bool,
}

impl Completion {
    pub(crate) fn has_visible_overlay(&self) -> bool {
        matches!(self.reply.as_deref(), Ok([HostCommand::SetOverlay { nodes }]) if !nodes.is_empty())
    }

    pub(crate) fn call(&self) -> &Call {
        self.invocation.call()
    }

    pub(crate) fn transport_error(&self) -> Option<ErrorCode> {
        self.transport_fault
            .then(|| self.reply.as_ref().err().copied())
            .flatten()
    }

    pub(crate) fn finish<T>(
        self,
        index: &ManifestIndex,
        session: &mut Session,
        current: Scope,
        actual: Access,
        apply: impl FnOnce(&[HostCommand]) -> T,
    ) -> Result<T, ErrorCode> {
        let owner = self.invocation.registration();
        if index.get(owner).is_none() {
            if session.is_enabled(owner) {
                session.disable();
            }
            return Err(ErrorCode::StaleHandle);
        }
        let call = &self.invocation.call;
        let applied = session.execute(index, call, current, actual, || {
            self.reply.map(|cmds| apply(&cmds))
        });
        if self.transport_fault && (applied.is_ok() || matches!(applied, Err(ErrorCode::Timeout))) {
            session.fault(call.worker());
        }
        applied?
    }
}

fn decode(
    bytes: &[u8],
    capability: Capability,
    command_id: Option<&str>,
) -> Result<Vec<HostCommand>, ErrorCode> {
    if bytes.len() > MESSAGE_LIMIT {
        return Err(ErrorCode::QuotaExceeded);
    }
    let ok = match bounded_json::decode_exact::<Reply<HostCommand>>(bytes, MESSAGE_LIMIT)
        .map_err(|_| ErrorCode::InvalidArgument)?
    {
        Reply::Ok { ok } => ok,
        Reply::Error { error } => {
            return Err(ErrorCode::from_i32(error.code).unwrap_or(ErrorCode::InvalidArgument));
        }
    };
    if ok.len() > COMMAND_LIMIT {
        return Err(ErrorCode::QuotaExceeded);
    }
    let grants = BTreeSet::from([capability]);
    if capability == Capability::UiOverlay {
        let [HostCommand::SetOverlay { nodes }] = ok.as_slice() else {
            return Err(ErrorCode::Denied);
        };
        if command_id.is_none() || !ok[0].authorized(&grants) {
            return Err(ErrorCode::Denied);
        }
        overlay::validate(nodes)?;
        return Ok(ok);
    }
    if capability == Capability::ReadSelectedResource {
        let [HostCommand::ViewerResult { request_id, result }] = ok.as_slice() else {
            return Err(ErrorCode::Denied);
        };
        if request_id.0 == 0
            || !matches!(result, iris_api::v2::ViewerResult::Display { .. })
            || result.validate().is_err()
            || !ok[0].authorized(&grants)
        {
            return Err(ErrorCode::Denied);
        }
        return Ok(ok);
    }
    if matches!(capability, Capability::UiModal | Capability::UiDockPanel) {
        if !panel_requested(capability, command_id, &ok)
            || !ok.iter().all(|c| c.authorized(&grants))
        {
            return Err(ErrorCode::Denied);
        }
        return Ok(ok);
    }
    for command in &ok {
        let (HostCommand::ShowToast { message } | HostCommand::ShowOsd { message }) = command
        else {
            return Err(ErrorCode::Denied);
        };
        if !command.authorized(&grants) {
            return Err(ErrorCode::Denied);
        }
        if message.trim().is_empty() || message.len() > 1024 || has_control_or_bidi(message) {
            return Err(ErrorCode::InvalidArgument);
        }
    }
    Ok(ok)
}

#[cfg(test)]
mod tests;
