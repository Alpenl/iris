//! Host side of one lazy control instance. No package lookup, executable
//! discovery, process creation or engine initialization happens on enable.
//! The trusted adapter supplies a transport only after checking its installation.
mod chunks;
mod events;
pub use chunks::{ChunkMode, Chunks};
pub use events::Subscription;

use crate::{
    grants::{Access, Binding, Requester, Scope},
    manifest::{ManifestIndex, Registration},
    session::{Call, Session},
};
use iris_api::v2::{
    COMMAND_LIMIT, Capability, ErrorCode, HostCommand, HostEvent, MESSAGE_LIMIT, Reply,
};
use iris_base::{bounded_json, rt::CancelToken, text::has_control_or_bidi};
use std::{collections::BTreeSet, time::Instant};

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
        if actual.requester != Requester::User
            || !matches!(
                actual.capability,
                Capability::ReadState | Capability::Notifications | Capability::MediaEnhance
            )
        {
            return Err(ErrorCode::Denied);
        }
        let manifest = index
            .get(&self.registration)
            .ok_or(ErrorCode::StaleHandle)?;
        let command = manifest
            .commands
            .iter()
            .find(|c| c.id == id)
            .ok_or(ErrorCode::Unsupported)?;
        let call = self
            .session
            .begin(index, binding, current, actual, deadline)?;
        Ok(Invocation {
            call,
            id: command.id.clone(),
            capability: actual.capability,
            dispatched: false,
            opened_chunks: false,
        })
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
        if index.get(&self.registration).is_none() {
            self.disable();
            return Err(ErrorCode::StaleHandle);
        }
        let call = &result.invocation.call;
        let applied = self.session.execute(index, call, current, actual, || {
            result.reply.map(|commands| apply(&commands))
        });
        if result.transport_fault && (applied.is_ok() || matches!(applied, Err(ErrorCode::Timeout)))
        {
            self.fault(call.worker());
        }
        applied?
    }
}

/// Move to a managed worker. Dropping an abandoned job also cancels its
/// reservation so the next host timer tick can recover its pending slot.
pub struct Invocation {
    call: Call,
    id: String,
    capability: Capability,
    dispatched: bool,
    opened_chunks: bool,
}

impl Invocation {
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
        mut self,
        transport: impl FnOnce(&mut Self, HostEvent<()>) -> Result<Vec<u8>, ErrorCode>,
    ) -> Completion {
        let response = self.check().and_then(|()| {
            self.dispatched = true;
            let event = HostEvent::Command {
                id: self.id.clone(),
                snapshot: None,
            };
            let bytes = transport(&mut self, event);
            self.check().and(bytes)
        });
        // A guest may report an operation error. Only the trusted transport
        // can attribute a timeout or a process failure to this worker.
        let transport_fault = self.dispatched
            && matches!(
                &response,
                Err(ErrorCode::Timeout | ErrorCode::IoError | ErrorCode::Internal)
            );
        let reply = response.and_then(|bytes| decode(&bytes, self.capability));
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
        if self.call.starts_worker() && !self.dispatched {
            self.call.worker().cancel();
        }
    }
}

pub struct Completion {
    invocation: Invocation,
    reply: Result<Vec<HostCommand>, ErrorCode>,
    transport_fault: bool,
}

fn decode(bytes: &[u8], capability: Capability) -> Result<Vec<HostCommand>, ErrorCode> {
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
