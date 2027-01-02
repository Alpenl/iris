//! One installation and one view per session. A command can be queued only
//! through the binding captured by the control. Only the final synchronous
//! effect runs in execute, after checking the current host-owned facts again.

use crate::{
    grants::{Access, Binding, Requester, Scope},
    manifest::{ManifestIndex, Registration},
};
use iris_api::v2::{COMMAND_LIMIT, Capability, ErrorCode, Manifest};
use iris_base::rt::{CancelToken, Deadline};
use std::{collections::BTreeMap, sync::Arc, time::Instant};

enum State {
    Dormant,
    Running(CancelToken),
    Disabled,
    Faulted,
}

#[derive(Clone)]
pub struct Call {
    binding: Binding,
    extra_bindings: Arc<[Binding]>,
    deadline: Deadline,
    cancel: CancelToken,
    worker: CancelToken,
    starts_worker: bool,
}

impl Call {
    pub fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }

    pub fn deadline(&self) -> Deadline {
        self.deadline
    }

    /// The first authorized call owns startup. Report an asynchronous exit
    /// with this worker identity, even when no commands remain pending.
    pub fn starts_worker(&self) -> bool {
        self.starts_worker
    }

    pub fn worker(&self) -> &CancelToken {
        &self.worker
    }

    pub(crate) fn check_live(&self) -> Result<(), ErrorCode> {
        if self.cancel.is_cancelled() || self.worker.is_cancelled() {
            Err(ErrorCode::Cancelled)
        } else if self.deadline.is_expired() {
            Err(ErrorCode::Timeout)
        } else {
            Ok(())
        }
    }

    pub(crate) fn is_live(&self) -> bool {
        self.check_live().is_ok()
    }
}

/// A static view is bound to one session generation and, when selected,
/// the exact theme decision. It never conveys authority to run a module.
#[derive(Clone)]
pub struct Configuration {
    registration: Registration,
    generation: Arc<()>,
    theme: Option<Binding>,
}

impl Configuration {
    pub fn registration(&self) -> &Registration {
        &self.registration
    }

    pub fn belongs_to(&self, session: &Session) -> bool {
        Arc::ptr_eq(&self.generation, &session.generation)
    }

    pub fn current(&self, index: &ManifestIndex, session: &Session) -> bool {
        self.belongs_to(session)
            && session.is_enabled(&self.registration)
            && index
                .get(&self.registration)
                .is_some_and(|m| m.entry.is_none())
            && self.theme.as_ref().is_none_or(|theme| {
                session
                    .lookup(theme.access())
                    .is_ok_and(|now| now.same_grant(theme))
            })
    }
}

/// Identifies one activation for cleanup, including after its last permission
/// was revoked. A later reload has a different identity even in the same view.
/// This handle cannot authorize work.
#[derive(Clone)]
pub struct SessionId(Arc<()>);

impl SessionId {
    pub fn belongs_to(&self, session: &Session) -> bool {
        Arc::ptr_eq(&self.0, &session.generation)
    }
}

pub struct Session {
    generation: Arc<()>,
    registration: Registration,
    scope: Scope,
    state: State,
    grants: BTreeMap<(Capability, Requester), Binding>,
    pending: Vec<Call>,
}

impl Session {
    pub fn identity(&self) -> SessionId {
        SessionId(self.generation.clone())
    }

    pub fn enabled(registration: Registration, scope: Scope) -> Self {
        Self {
            generation: Arc::new(()),
            registration,
            scope,
            state: State::Dormant,
            grants: BTreeMap::new(),
            pending: Vec::new(),
        }
    }

    /// Bind a user-confirmed, declarative-only contribution without activating
    /// a worker. Optional themes require a user grant for this exact view.
    pub fn configuration(
        &self,
        index: &ManifestIndex,
        theme: Option<Access>,
    ) -> Result<Configuration, ErrorCode> {
        let manifest = index
            .get(&self.registration)
            .ok_or(ErrorCode::StaleHandle)?;
        if !self.is_enabled(&self.registration)
            || manifest.entry.is_some()
            || (manifest.workbench.is_none()
                && manifest.preset.is_none()
                && manifest.theme.is_none())
        {
            return Err(ErrorCode::Unsupported);
        }
        let theme = match theme {
            None => None,
            Some(a)
                if a.capability == Capability::UiTheme
                    && a.requester == Requester::User
                    && manifest.theme.is_some() =>
            {
                Some(self.bind(index, a)?)
            }
            Some(_) => return Err(ErrorCode::Denied),
        };
        Ok(Configuration {
            registration: self.registration.clone(),
            generation: self.generation.clone(),
            theme,
        })
    }

    /// Installation identity survives disable and cancellation. This is
    /// only for retiring records, never for authorizing a call.
    pub fn registered_for(&self, registration: &Registration) -> bool {
        &self.registration == registration
    }

    pub fn is_enabled(&self, registration: &Registration) -> bool {
        self.registered_for(registration)
            && matches!(self.scope, Scope::Normal { .. })
            && (matches!(self.state, State::Dormant) || self.is_active())
    }

    pub fn is_active(&self) -> bool {
        matches!(&self.state, State::Running(worker) if !worker.is_cancelled())
    }

    /// For contribution discovery only. A visible command conveys no right
    /// to execute it, and a workflow grant cannot light up a user command.
    pub fn allows(&self, registration: &Registration, capability: Capability) -> bool {
        self.is_enabled(registration)
            && self
                .grants
                .get(&(capability, Requester::User))
                .is_some_and(|grant| !grant.expires().is_expired())
    }

    /// Display and revoke grants held by any requester in this session.
    /// Callers must also check the live registration in the index. This does
    /// not make a delegated grant available to a user command.
    pub fn has_grant(&self, registration: &Registration, capability: Capability) -> bool {
        self.is_enabled(registration)
            && self.grants.values().any(|grant| {
                grant.access().capability == capability && !grant.expires().is_expired()
            })
    }

    fn check<'a>(
        &self,
        index: &'a ManifestIndex,
        access: Access,
    ) -> Result<&'a Manifest, ErrorCode> {
        let manifest = index
            .get(&self.registration)
            .ok_or(ErrorCode::StaleHandle)?;
        if !self.is_enabled(&self.registration)
            || !manifest.permissions.contains(&access.capability)
        {
            return Err(ErrorCode::Denied);
        }
        Ok(manifest)
    }

    /// Record a decision made in the trusted app. A new decision replaces the
    /// previous scope of this requester and capability, even for equal values.
    pub fn grant(
        &mut self,
        index: &ManifestIndex,
        approver: Requester,
        access: Access,
        expires: Instant,
    ) -> Result<(), ErrorCode> {
        self.expire();
        self.check(index, access)?;
        let expires = Deadline::at(expires);
        if approver != Requester::User || !access.can_grant() || expires.is_expired() {
            return Err(ErrorCode::Denied);
        }
        // A worker that has seen local material must not gain an outbound
        // channel. Use a different session for a reviewed delivery.
        if self
            .grants
            .values()
            .any(|g| g.access().outbound() != access.outbound())
        {
            return Err(ErrorCode::Denied);
        }
        let key = (access.capability, access.requester);
        if self.grants.len() == COMMAND_LIMIT && !self.grants.contains_key(&key) {
            return Err(ErrorCode::QuotaExceeded);
        }
        self.grants.insert(key, Binding::new(access, expires));
        self.retire();
        Ok(())
    }

    pub fn bind(&self, index: &ManifestIndex, access: Access) -> Result<Binding, ErrorCode> {
        self.check(index, access)?;
        self.lookup(access).cloned()
    }

    /// Revalidate the precise decision rendered by a control, without
    /// activating a worker. Dispatch still goes through begin and execute.
    pub fn holds(&self, index: &ManifestIndex, access: Access, binding: &Binding) -> bool {
        self.bind(index, access)
            .is_ok_and(|active| active.same_grant(binding))
    }

    fn lookup(&self, access: Access) -> Result<&Binding, ErrorCode> {
        self.grants
            .get(&(access.capability, access.requester))
            .filter(|g| g.access() == access && !g.expires().is_expired())
            .ok_or(ErrorCode::Denied)
    }

    fn validate(
        &self,
        index: &ManifestIndex,
        binding: &Binding,
        scope: Scope,
        actual: Access,
    ) -> Result<(), ErrorCode> {
        if scope != self.scope || binding.access() != actual {
            return Err(ErrorCode::StaleHandle);
        }
        if self.check(index, actual)?.entry.is_none() {
            return Err(ErrorCode::Unsupported);
        }
        if !self.lookup(actual)?.same_grant(binding) {
            return Err(ErrorCode::StaleHandle);
        }
        Ok(())
    }

    pub fn begin(
        &mut self,
        index: &ManifestIndex,
        binding: &Binding,
        scope: Scope,
        actual: Access,
        deadline: Instant,
    ) -> Result<Call, ErrorCode> {
        self.begin_with_grants(index, binding, &[], scope, actual, deadline)
    }

    pub(crate) fn begin_with_grants(
        &mut self,
        index: &ManifestIndex,
        binding: &Binding,
        extra_grants: &[(Access, Binding)],
        scope: Scope,
        actual: Access,
        deadline: Instant,
    ) -> Result<Call, ErrorCode> {
        self.expire();
        self.validate(index, binding, scope, actual)?;
        let mut end = deadline.min(binding.expires().instant());
        for (extra_access, extra_binding) in extra_grants {
            self.validate(index, extra_binding, scope, *extra_access)?;
            end = end.min(extra_binding.expires().instant());
        }
        let deadline = Deadline::at(end);
        if deadline.is_expired() {
            return Err(ErrorCode::Timeout);
        }
        if self.pending.len() == COMMAND_LIMIT
            || (actual.outbound() && self.pending.iter().any(|c| c.binding.same_grant(binding)))
        {
            return Err(ErrorCode::Backpressure);
        }
        if actual.capability == Capability::ReadSelectedResource && !binding.claim_viewer() {
            return Err(ErrorCode::Denied);
        }
        let starts_worker = matches!(self.state, State::Dormant);
        if starts_worker {
            self.state = State::Running(CancelToken::new());
        }
        let State::Running(worker) = &self.state else {
            return Err(ErrorCode::BadState);
        };
        let extra_bindings: Arc<[Binding]> = extra_grants.iter().map(|(_, b)| b.clone()).collect();
        let call = Call {
            binding: binding.clone(),
            extra_bindings,
            deadline,
            // A background shutdown cannot wait for the owning UI to poll
            // the session. Interrupt blocked readers as well as the guest.
            cancel: worker.child().map_err(|_| ErrorCode::Cancelled)?,
            worker: worker.clone(),
            starts_worker,
        };
        self.pending.push(call.clone());
        Ok(call)
    }

    fn validate_call(
        &self,
        index: &ManifestIndex,
        call: &Call,
        scope: Scope,
        actual: Access,
    ) -> Result<(), ErrorCode> {
        self.validate(index, &call.binding, scope, actual)?;
        for extra in call.extra_bindings.iter() {
            self.validate(index, extra, scope, extra.access())?;
        }
        Ok(())
    }

    /// Consume the reply once, including rejected attempts. Never carry the
    /// checked result across another await or retry an uncertain delivery.
    pub fn execute<T>(
        &mut self,
        index: &ManifestIndex,
        call: &Call,
        scope: Scope,
        actual: Access,
        effect: impl FnOnce() -> T,
    ) -> Result<T, ErrorCode> {
        let pending = self.take(call);
        if let Err(error) = self.validate_call(index, call, scope, actual) {
            if let Some(rejected) = pending {
                rejected.cancel.cancel();
            }
            return Err(error);
        }
        if let Err(error) = call.check_live() {
            call.cancel.cancel();
            return Err(error);
        }
        pending.ok_or(ErrorCode::StaleHandle)?;
        if actual.outbound() {
            self.grants.remove(&(actual.capability, actual.requester));
        }
        let result = effect();
        self.retire();
        Ok(result)
    }

    fn take(&mut self, call: &Call) -> Option<Call> {
        let pos = self
            .pending
            .iter()
            .position(|c| c.cancel.same_token(&call.cancel))?;
        Some(self.pending.swap_remove(pos))
    }

    pub fn cancel(&mut self, call: &Call) -> bool {
        self.take(call).is_some_and(|c| c.cancel.cancel())
    }

    /// Roll back a `Call` that failed before being assigned to any worker/lane.
    /// If this call transitioned the session from `Dormant` to `Running` and no
    /// other calls remain pending on that worker, cancel the unstarted worker
    /// token and restore `State::Dormant` without faulting the session.
    pub(crate) fn abort_unassigned(&mut self, call: &Call) {
        let taken = self.take(call);
        call.cancel.cancel();
        if taken.as_ref().is_some_and(|c| c.starts_worker)
            && self.pending.is_empty()
            && matches!(&self.state, State::Running(worker) if worker.same_token(&call.worker))
        {
            call.worker.cancel();
            self.state = State::Dormant;
        }
    }

    pub fn revoke(&mut self, capability: Capability) {
        self.grants.retain(|(cap, _), _| *cap != capability);
        self.retire();
    }

    /// Run on the host timer as well as before accepting new work.
    pub fn expire(&mut self) {
        if matches!(&self.state, State::Running(worker) if worker.is_cancelled()) {
            self.stop(State::Faulted);
            return;
        }
        self.grants.retain(|_, g| !g.expires().is_expired());
        self.retire();
    }

    fn retire(&mut self) {
        self.pending.retain(|call| {
            let holds = |binding: &Binding| {
                let access = binding.access();
                self.grants
                    .get(&(access.capability, access.requester))
                    .is_some_and(|g| g.same_grant(binding))
            };
            let keep = !call.deadline.is_expired()
                && !call.cancel.is_cancelled()
                && holds(&call.binding)
                && call.extra_bindings.iter().all(holds);
            if !keep {
                call.cancel.cancel();
            }
            keep
        });
        if self.grants.is_empty()
            && let State::Running(worker) = &self.state
        {
            worker.cancel();
            self.state = State::Dormant;
        }
    }

    pub fn fault(&mut self, worker: &CancelToken) -> bool {
        if !matches!(&self.state, State::Running(current) if current.same_token(worker)) {
            return false;
        }
        self.stop(State::Faulted);
        true
    }

    /// A reload never re-enables an instance the host disabled or suspended.
    pub fn reload(&mut self, scope: Scope) {
        if matches!(self.state, State::Dormant | State::Running(_)) {
            self.stop(State::Dormant);
            self.generation = Arc::new(());
            self.scope = scope;
        }
    }

    pub fn disable(&mut self) {
        self.stop(State::Disabled);
    }

    fn stop(&mut self, state: State) {
        self.grants.clear();
        if let State::Running(worker) = std::mem::replace(&mut self.state, state) {
            worker.cancel();
        }
        self.retire();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.disable();
    }
}
