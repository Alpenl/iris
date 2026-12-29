//! Authorizations retained by a native learning surface. All handles come
//! from the declaring session. A new grant cannot revive a mounted control.
use super::{Capability, ErrorCode, Host, Invocation};
use crate::{
    grants::{Access, Binding, Requester, Scope},
    manifest::{ManifestIndex, Registration},
    session::Session,
};
use std::time::Instant;

#[derive(Clone)]
pub struct Authorization {
    owner: Registration,
    scope: Scope,
    instance: u64,
    approvals: Vec<Binding>,
}

impl Authorization {
    pub fn capture(
        index: &ManifestIndex,
        session: &Session,
        owner: &Registration,
        scope: Scope,
        instance: u64,
        accesses: impl IntoIterator<Item = Access>,
    ) -> Result<Self, ErrorCode> {
        if instance == 0
            || !matches!(scope, Scope::Normal { .. })
            || !session.is_enabled(owner)
            || index.get(owner).is_none_or(|m| m.entry.is_none())
        {
            return Err(ErrorCode::Denied);
        }
        let approvals: Vec<_> = accesses
            .into_iter()
            .filter(|a| a.requester == Requester::User && !a.outbound())
            .filter_map(|a| session.bind(index, a).ok())
            .collect();
        if approvals.is_empty() {
            return Err(ErrorCode::Denied);
        }
        Ok(Self {
            owner: owner.clone(),
            scope,
            instance,
            approvals,
        })
    }
    pub fn owner(&self) -> &Registration {
        &self.owner
    }
    pub fn scope(&self) -> Scope {
        self.scope
    }
    pub fn expires(&self) -> Option<Instant> {
        self.approvals.iter().map(|a| a.expires().instant()).min()
    }
    pub fn contains(&self, cap: Capability) -> bool {
        self.approvals.iter().any(|a| a.access().capability == cap)
    }
    fn current(&self, index: &ManifestIndex, s: &Session) -> bool {
        s.is_enabled(&self.owner) && self.approvals.iter().all(|a| s.holds(index, a.access(), a))
    }
    pub fn available(&self, index: &ManifestIndex, sessions: &[Session]) -> bool {
        sessions.iter().any(|s| self.current(index, s))
    }

    pub fn with<T>(
        &self,
        index: &ManifestIndex,
        sessions: &mut [Session],
        cap: Capability,
        apply: impl FnOnce(&mut Host<'_>, &Binding) -> Result<T, ErrorCode>,
    ) -> Result<T, ErrorCode> {
        let binding = self
            .approvals
            .iter()
            .find(|a| a.access().capability == cap)
            .ok_or(ErrorCode::Denied)?;
        let session = sessions
            .iter_mut()
            .find(|s| self.current(index, s))
            .ok_or(ErrorCode::StaleHandle)?;
        apply(
            &mut Host {
                index,
                registration: &self.owner,
                instance: self.instance,
                session,
                scope: self.scope,
                access: binding.access(),
                source: None,
            },
            binding,
        )
    }

    /// Retain a pending call while work is queued outside the main thread.
    /// The owning panel cancels it on dismissal. Expiry and revocation are
    /// also observed inside the profile writer, before the transaction.
    pub fn lease(
        &self,
        index: &ManifestIndex,
        sessions: &mut [Session],
        cap: Capability,
    ) -> Result<Invocation, ErrorCode> {
        self.with(index, sessions, cap, |host, b| {
            let deadline = b.expires().instant();
            let pending = Invocation::begin(host, b, deadline)?;
            Invocation::begin(host, b, deadline)?.finish(host, &[cap], || pending)
        })
    }
}
