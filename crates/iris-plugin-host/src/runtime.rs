//! Host side of one lazy control instance. No package lookup, executable
//! discovery, process creation or engine initialization happens on enable.
//! The trusted adapter supplies a transport only after checking its installation.
mod chunks;
mod events;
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

/// A request to open the host's local comparison, using the existing v2
/// command and modal. The guest receives neither file names nor pixels.
pub const PHOTO_COMPARE: &str = "photo_compare";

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

/// Static match for a declared command on a validated script (`plugin.js`) manifest.
/// A declaration confers no authority to execute without a live user grant.
pub fn declares_script_command(manifest: &Manifest, id: &str) -> bool {
    PackageEntry::from_manifest(manifest) == Ok(PackageEntry::Script)
        && manifest.settings_command_id.as_deref() != Some(id)
        && manifest.commands.iter().any(|c| c.id == id)
}

/// Static match for a declared UI panel on a validated script (`plugin.js`) manifest.
/// A declaration confers no authority to mount or execute without a live user grant.
pub fn declares_script_panel(manifest: &Manifest, id: &str) -> bool {
    if PackageEntry::from_manifest(manifest) != Ok(PackageEntry::Script)
        || manifest.settings_command_id.as_deref() == Some(id)
        || !iris_api::is_valid_id(id)
    {
        return false;
    }
    let dock = manifest.permissions.contains(&Capability::UiDockPanel)
        && manifest.subscribe_events.iter().any(|e| e == "dock_panel")
        && manifest.dock_panels.iter().any(|p| p.id == id);
    let surface = manifest.permissions.iter().any(|cap| {
        matches!(
            cap,
            Capability::UiSidebar | Capability::UiModal | Capability::UiToolbar
        )
    });
    dock || surface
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
        (Capability::UiModal, Some(PHOTO_COMPARE), _) => comparison_requested(commands),
        _ => false,
    }
}

fn comparison_requested(commands: &[HostCommand]) -> bool {
    let [HostCommand::OpenModal { modal }] = commands else {
        return false;
    };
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

    /// Run a session-scoped operation (such as submitting or finishing a runner
    /// request) while preserving `Runtime`'s expiry and feed pruning invariants.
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

    /// Called by the existing host timer. Removing and re-registering the same
    /// ID must retire both outstanding calls and the old subscription.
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

    /// Report an unexpected process exit even when the last command has finished.
    /// An old process cannot fault a new activation.
    pub fn fault(&mut self, worker: &CancelToken) -> bool {
        let stopped = self.session.fault(worker);
        if stopped {
            self.feed = None;
        }
        stopped
    }

    /// The local control lane accepts explicit user commands only. A service,
    /// page or event cannot use this method to start a nested invocation.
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
        // Host panels require the installed runner's release check. A
        // caller-supplied transport must never synthesize this activation.
        if matches!(
            actual.capability,
            Capability::UiModal | Capability::UiDockPanel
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

    /// Consume a reply exactly once. The callback handles only the local,
    /// non-recursive effects checked below, synchronously on the owner.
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

/// Move to a managed worker. Dropping an abandoned job also cancels its
/// reservation so the next host timer tick can recover its pending slot.
pub struct Invocation {
    registration: Registration,
    scope: Scope,
    declaration: ring::digest::Digest,
    binding: Binding,
    call: Call,
    command: Option<String>,
    capability: Capability,
    assigned: bool,
    dispatched: bool,
    opened_chunks: bool,
}

fn fingerprint(manifest: &iris_api::v2::Manifest) -> Result<ring::digest::Digest, ErrorCode> {
    let bytes =
        bounded_json::encode(manifest, MESSAGE_LIMIT).map_err(|_| ErrorCode::QuotaExceeded)?;
    Ok(ring::digest::digest(&ring::digest::SHA256, &bytes))
}

impl Invocation {
    // Both Runtime and the desktop use the caller's existing grant holder.
    pub(crate) fn begin(
        session: &mut Session,
        index: &ManifestIndex,
        command: (&Registration, &str),
        binding: &Binding,
        current: Scope,
        actual: Access,
        deadline: Instant,
    ) -> Result<Self, ErrorCode> {
        let (registration, id) = command;
        if actual.requester != Requester::User {
            return Err(ErrorCode::Denied);
        }
        let manifest = index.get(registration).ok_or(ErrorCode::StaleHandle)?;
        match actual.capability {
            Capability::ReadState | Capability::Notifications | Capability::MediaEnhance => {}
            Capability::UiModal if id == PHOTO_COMPARE => {}
            Capability::UiDockPanel if declares_panel(manifest, id) => {}
            _ => return Err(ErrorCode::Denied),
        }
        if !session.is_enabled(registration) {
            return Err(ErrorCode::Denied);
        }
        let command = manifest
            .commands
            .iter()
            .find(|c| c.id == id)
            .ok_or(ErrorCode::Unsupported)?;
        let declaration = fingerprint(manifest)?;
        let call = session.begin(index, binding, current, actual, deadline)?;
        Ok(Self {
            registration: registration.clone(),
            scope: current,
            declaration,
            binding: binding.clone(),
            call,
            command: Some(command.id.clone()),
            capability: actual.capability,
            assigned: false,
            dispatched: false,
            opened_chunks: false,
        })
    }

    /// Reserved for the installed viewer runner. Never synthesize a command
    /// name or let a caller-provided command transport acquire this capability.
    pub(crate) fn begin_viewer(
        session: &mut Session,
        index: &ManifestIndex,
        owner: &Registration,
        binding: &Binding,
        current: Scope,
        actual: Access,
        deadline: Instant,
    ) -> Result<Self, ErrorCode> {
        let manifest = index.get(owner).ok_or(ErrorCode::StaleHandle)?;
        if !supports_viewer(manifest)
            || !session.is_enabled(owner)
            || actual.capability != Capability::ReadSelectedResource
            || actual.requester != Requester::User
        {
            return Err(ErrorCode::Denied);
        }
        let declaration = fingerprint(manifest)?;
        let call = session.begin(index, binding, current, actual, deadline)?;
        Ok(Self {
            registration: owner.clone(),
            scope: current,
            declaration,
            binding: binding.clone(),
            call,
            command: None,
            capability: actual.capability,
            assigned: false,
            dispatched: false,
            opened_chunks: false,
        })
    }

    /// A managed worker has accepted this invocation. Dropping the first
    /// queued operation now cancels only that operation, not its neighbors.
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

    pub(crate) fn manifest_matches(&self, manifest: &iris_api::v2::Manifest) -> bool {
        fingerprint(manifest).is_ok_and(|digest| digest.as_ref() == self.declaration.as_ref())
    }

    pub fn call(&self) -> &Call {
        &self.call
    }

    pub fn check(&self) -> Result<(), ErrorCode> {
        if self.call.cancel_token().is_cancelled() || self.call.worker().is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        if self.call.deadline().is_expired() {
            return Err(ErrorCode::Timeout);
        }
        Ok(())
    }

    /// A trusted transport must obey both cancellation tokens and the absolute
    /// deadline, and reject an oversized length before reading the body.
    /// It returns the existing v2 control reply, never raw media.
    pub fn exchange(
        self,
        transport: impl FnOnce(&mut Self, HostEvent<()>) -> Result<Vec<u8>, ErrorCode>,
    ) -> Completion {
        self.dispatch(|job| {
            let event = HostEvent::Command {
                id: job.command.clone().ok_or(ErrorCode::Denied)?,
                snapshot: None,
            };
            transport(job, event)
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
        // A guest may report an operation error. Only the trusted transport
        // can attribute a timeout or a process failure to this worker.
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
    pub(crate) fn transport_error(&self) -> Option<ErrorCode> {
        if self.transport_fault {
            self.reply.as_ref().err().copied()
        } else {
            None
        }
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
            self.reply.map(|commands| apply(&commands))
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
    let reply: Reply<HostCommand> =
        bounded_json::decode_exact(bytes, MESSAGE_LIMIT).map_err(|_| ErrorCode::InvalidArgument)?;
    let ok = match reply {
        Reply::Ok { ok } => ok,
        Reply::Error { error } => {
            return Err(ErrorCode::from_i32(error.code).unwrap_or(ErrorCode::InvalidArgument));
        }
    };
    if ok.len() > COMMAND_LIMIT {
        return Err(ErrorCode::QuotaExceeded);
    }
    let grants = BTreeSet::from([capability]);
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
            || !ok.iter().all(|command| command.authorized(&grants))
        {
            return Err(ErrorCode::Denied);
        }
        return Ok(ok);
    }
    for command in &ok {
        // Control completion is not a general-purpose command dispatcher.
        // Delivery, networking, writes and service calls need separate grants.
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
