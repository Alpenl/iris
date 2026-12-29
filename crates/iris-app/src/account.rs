//! Per-profile application policy. The desktop keeps browser state, PKCE,
//! secrets and network operations in their own adapters. No credentials,
//! addresses or user-supplied account names enter these decisions.
use iris_core::ProfileMode;
use std::{
    collections::BTreeMap,
    num::NonZeroU64,
    sync::{Arc, Weak},
    time::Instant,
};

pub mod sync;

#[cfg(test)]
mod tests;

/// Stable local keys assigned by the trusted adapter. Never an email, a
/// bearer token, a browser state parameter, or a hash of those values.
pub type Id = NonZeroU64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Local {
    pub channel: Id,
    pub profile: Id,
    pub device: Id,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Space {
    pub service: Id,
    pub account: Id,
    pub space: Id,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Google,
    GitHub,
}

impl Provider {
    fn other(self) -> Self {
        match self {
            Self::Google => Self::GitHub,
            Self::GitHub => Self::Google,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Methods {
    Only(Provider),
    Both,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    pub space: Space,
    pub methods: Methods,
}

/// Endpoint IDs resolve to a specific approved service path. A GitHub login
/// does not imply permission for any repository or plugin installation.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum External {
    PrivateRepository {
        installation: Id,
        account: Id,
        repository: Id,
    },
    Source {
        installation: Id,
        service: Id,
        account: Id,
        endpoint: Id,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Authority {
    Iris(Space),
    External(External),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    pub local: Local,
    pub authority: Authority,
    /// Opaque handle for this particular grant. Compare it before removal
    /// so delayed cleanup cannot erase a subsequent login in the same slot.
    pub credential: Id,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retention {
    System,
    SessionOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultError {
    Unavailable,
    ChangedOrUnreadable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Disabled,
    Busy,
    SignInRequired,
    SignOutRequired,
    AlreadyBound,
    NotBound,
    LastProvider,
    OwnedElsewhere,
    Stale,
    Expired,
    WrongTarget,
    VaultConflict,
    Unavailable,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Login(Provider),
    Bind(Provider),
    Unbind(Provider),
    Authorize(External),
}

impl Action {
    fn browser(self) -> Option<Provider> {
        match self {
            Self::Login(p) | Self::Bind(p) => Some(p),
            _ => None,
        }
    }
}

/// The adapter retains this locally alongside a *separate* one-use browser
/// transaction. Neither this handle nor its fields authenticate a redirect.
pub struct Request {
    action: Action,
    local: Local,
    opening: Id,
    service: Option<Id>,
    origin: Option<Space>,
    lifetime: Weak<()>,
    deadline: Instant,
}

impl Request {
    pub fn action(&self) -> Action {
        self.action
    }
    pub fn local(&self) -> Local {
        self.local
    }
    pub fn profile_session(&self) -> Id {
        self.opening
    }
    pub fn service(&self) -> Option<Id> {
        self.service
    }
    pub fn origin(&self) -> Option<Space> {
        self.origin
    }

    /// Recheck before opening the browser and again before exchange.
    pub fn live(&self, now: Instant) -> bool {
        now < self.deadline && self.lifetime.strong_count() != 0
    }
}

/// Retain the local request identity across asynchronous transport and
/// decoding. It is never serialized or supplied by the recipient.
pub struct Response<T> {
    origin: Weak<()>,
    value: T,
}

impl<T> Response<T> {
    pub fn map<U>(self, decode: impl FnOnce(T) -> U) -> Response<U> {
        Response {
            origin: self.origin,
            value: decode(self.value),
        }
    }
}

struct Pending {
    lifetime: Arc<()>,
    action: Action,
    deadline: Instant,
    callback_used: bool,
    in_flight: bool,
}

pub enum Granted {
    Iris(Identity),
    External(External),
}

/// Authenticated service result, never data supplied by a plugin or browser.
pub struct Reply {
    pub device: Id,
    pub expires_at: Instant,
    pub grant: Granted,
    pub credential: Id,
}

struct Permission {
    lifetime: Arc<()>,
    expires_at: Instant,
    slot: Slot,
    retention: Retention,
}

/// A request in flight cannot keep its grant alive after revocation.
pub struct Lease {
    permission: Weak<()>,
    session: Weak<()>,
    expires_at: Instant,
    slot: Slot,
    retention: Retention,
}

impl Lease {
    pub fn live(&self, now: Instant) -> bool {
        now < self.expires_at
            && self.permission.strong_count() != 0
            && self.session.strong_count() != 0
    }

    pub fn retention(&self) -> Retention {
        self.retention
    }
}

/// Default is a guest without a normal profile, including safe/private
/// startup. No initialization, sign-in, vault read or sync is implicit.
#[derive(Default)]
pub struct Account {
    profile: Option<(Local, Id)>,
    service: Option<Id>,
    session: Arc<()>,
    pending: Option<Pending>,
    signed_in: Option<(Identity, Permission)>,
    external: BTreeMap<External, Permission>,
    outbox: sync::Outbox,
}

impl Account {
    /// Use only for a successfully opened normal profile. An unconfigured
    /// Iris service does not disable independently chosen external sources.
    pub fn for_profile(mode: ProfileMode, local: Local, opening: Id, service: Option<Id>) -> Self {
        if mode != ProfileMode::Normal {
            return Self::default();
        }
        Self {
            profile: Some((local, opening)),
            service,
            ..Self::default()
        }
    }

    pub fn identity(&self, now: Instant) -> Option<Identity> {
        let (identity, permission) = self.signed_in.as_ref()?;
        (now < permission.expires_at).then_some(*identity)
    }

    pub fn begin(
        &mut self,
        action: Action,
        now: Instant,
        deadline: Instant,
    ) -> Result<Request, Error> {
        let (local, opening) = self.profile.ok_or(Error::Disabled)?;
        if now >= deadline {
            return Err(Error::Expired);
        }
        if self.pending.as_ref().is_some_and(|p| now < p.deadline) {
            return Err(Error::Busy);
        }
        let identity = self.identity(now);
        let (service, origin, deadline) = match action {
            Action::Authorize(_) => (None, None, deadline),
            Action::Login(_) => {
                if identity.is_some() {
                    return Err(Error::SignOutRequired);
                }
                (Some(self.service.ok_or(Error::Disabled)?), None, deadline)
            }
            Action::Bind(_) | Action::Unbind(_) => {
                let identity = identity.ok_or(Error::SignInRequired)?;
                identity.changed(action)?;
                let (_, permission) = self.signed_in.as_ref().ok_or(Error::SignInRequired)?;
                (
                    self.service,
                    Some(identity.space),
                    deadline.min(permission.expires_at),
                )
            }
        };
        let lifetime = Arc::new(());
        let request = Request {
            local,
            opening,
            action,
            service,
            origin,
            deadline,
            lifetime: Arc::downgrade(&lifetime),
        };
        self.pending = Some(Pending {
            lifetime,
            action,
            deadline,
            callback_used: false,
            in_flight: false,
        });
        Ok(request)
    }

    fn matches(&self, req: &Request) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| req.lifetime.ptr_eq(&Arc::downgrade(&p.lifetime)))
    }

    pub fn cancel(&mut self, req: &Request) -> bool {
        if !self.matches(req) {
            return false;
        }
        self.pending = None;
        true
    }

    fn check_request(&mut self, req: &Request, now: Instant) -> Result<(), Error> {
        if !self.matches(req) {
            return Err(Error::Stale);
        }
        if now >= req.deadline {
            self.pending = None;
            return Err(Error::Expired);
        }
        Ok(())
    }

    /// Called only after the browser adapter validates its one-use OAuth
    /// state. A duplicate callback cannot initiate another code exchange.
    pub fn accept_callback(
        &mut self,
        req: &Request,
        provider: Provider,
        now: Instant,
    ) -> Result<(), Error> {
        self.check_request(req, now)?;
        if req.action.browser() != Some(provider) {
            return Err(Error::WrongTarget);
        }
        let pending = self.pending.as_mut().ok_or(Error::Stale)?;
        if pending.callback_used {
            return Err(Error::Stale);
        }
        pending.callback_used = true;
        Ok(())
    }

    /// Bind one asynchronous service operation to the original request. A
    /// previously accepted browser callback cannot start a second exchange.
    pub fn exchange<T>(
        &mut self,
        req: &Request,
        now: Instant,
        send: impl FnOnce(&Request) -> T,
    ) -> Result<Response<T>, Error> {
        self.check_request(req, now)?;
        let pending = self.pending.as_mut().ok_or(Error::Stale)?;
        if pending.in_flight {
            return Err(Error::Stale);
        }
        if req.action.browser().is_some() && !pending.callback_used {
            return Err(Error::WrongTarget);
        }
        pending.in_flight = true;
        Ok(Response {
            origin: req.lifetime.clone(),
            value: send(req),
        })
    }

    /// Complete an asynchronous exchange after decoding on the trusted
    /// adapter. A misrouted response must not consume the current attempt.
    pub fn finish_response(
        &mut self,
        req: &Request,
        response: Response<Result<Reply, Error>>,
        now: Instant,
        remember: impl FnOnce(Slot) -> Result<(), VaultError>,
    ) -> Result<Retention, Error> {
        if !response.origin.ptr_eq(&req.lifetime) {
            return Err(Error::Stale);
        }
        self.complete(req, response.value, true, now, remember)
    }

    /// Commit a synchronous result. An exchange started above requires
    /// finish_response and cannot fall back to an uncorrelated result.
    pub fn finish(
        &mut self,
        req: &Request,
        result: Result<Reply, Error>,
        now: Instant,
        remember: impl FnOnce(Slot) -> Result<(), VaultError>,
    ) -> Result<Retention, Error> {
        self.complete(req, result, false, now, remember)
    }

    /// The host compares and stores an already staged secure credential.
    /// Unavailable vaults keep the adapter handle for this session only.
    fn complete(
        &mut self,
        req: &Request,
        result: Result<Reply, Error>,
        dispatched: bool,
        now: Instant,
        remember: impl FnOnce(Slot) -> Result<(), VaultError>,
    ) -> Result<Retention, Error> {
        self.check_request(req, now)?;
        if self
            .pending
            .as_ref()
            .is_none_or(|p| p.in_flight != dispatched)
        {
            return Err(Error::Stale);
        }
        let callback_used = self.pending.take().ok_or(Error::Stale)?.callback_used;
        let reply = result?;
        if req.action.browser().is_some() && !callback_used || reply.device != req.local.device {
            return Err(Error::WrongTarget);
        }
        if now >= reply.expires_at {
            return Err(Error::Expired);
        }
        let authority = match (req.action, &reply.grant) {
            (Action::Authorize(expected), Granted::External(g)) if expected == *g => {
                Authority::External(*g)
            }
            (Action::Login(provider), Granted::Iris(identity))
                if req.service == Some(identity.space.service)
                    && identity.methods != Methods::Only(provider.other()) =>
            {
                Authority::Iris(identity.space)
            }
            (Action::Bind(_) | Action::Unbind(_), Granted::Iris(identity)) => {
                let current = self.identity(now).ok_or(Error::Stale)?;
                if identity.space != current.space {
                    return Err(Error::OwnedElsewhere);
                }
                if req.origin != Some(current.space)
                    || identity.methods != current.changed(req.action)?
                {
                    return Err(Error::WrongTarget);
                }
                Authority::Iris(current.space)
            }
            _ => return Err(Error::WrongTarget),
        };
        let slot = Slot {
            local: req.local,
            authority,
            credential: reply.credential,
        };
        let retention = match remember(slot) {
            Ok(()) => Retention::System,
            Err(VaultError::Unavailable) => Retention::SessionOnly,
            Err(VaultError::ChangedOrUnreadable) => return Err(Error::VaultConflict),
        };
        let permission = Permission {
            lifetime: Arc::new(()),
            expires_at: reply.expires_at,
            slot,
            retention,
        };
        match reply.grant {
            Granted::Iris(identity) => {
                if matches!(req.action, Action::Login(_)) {
                    self.session = Arc::new(());
                }
                self.signed_in = Some((identity, permission));
            }
            Granted::External(key) => {
                self.external.insert(key, permission);
            }
        }
        Ok(retention)
    }

    pub fn lease(&self, target: Authority, now: Instant) -> Option<Lease> {
        let permission = match target {
            Authority::Iris(space) => {
                let (identity, permission) = self.signed_in.as_ref()?;
                if identity.space != space {
                    return None;
                }
                permission
            }
            Authority::External(key) => self.external.get(&key)?,
        };
        (now < permission.expires_at).then(|| Lease {
            permission: Arc::downgrade(&permission.lifetime),
            session: Arc::downgrade(&self.session),
            expires_at: permission.expires_at,
            slot: permission.slot,
            retention: permission.retention,
        })
    }

    pub fn current(&self, lease: &Lease, now: Instant) -> bool {
        lease.live(now) && lease.session.ptr_eq(&Arc::downgrade(&self.session))
    }

    /// Resolve the handle only at a trusted dispatch or delivery boundary,
    /// with the actual recipient selected independently of the lease.
    pub fn resolve(&self, lease: &Lease, target: Authority, now: Instant) -> Option<Slot> {
        (target == lease.slot.authority && self.current(lease, now)).then_some(lease.slot)
    }

    /// Invalidate local access first. Removing a pending grant also blocks
    /// its eventual reply, even if no credential has yet been installed.
    #[must_use = "remove only this revision from the credential service"]
    pub fn revoke(&mut self, key: External) -> Option<Slot> {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.action == Action::Authorize(key))
        {
            self.pending = None;
        }
        self.external.remove(&key).map(|p| p.slot)
    }

    /// External authorizations have their own owner. Cancel outstanding
    /// deliveries on a user switch, but never silently unlink other services.
    #[must_use = "clear this credential locally and show remote revocation as pending until confirmed"]
    pub fn logout(&mut self) -> Option<Slot> {
        // Cancelling an Iris login while still a guest is not a user switch.
        // Keep the guest's independent transfers and authorization requests.
        let Some((_, permission)) = self.signed_in.take() else {
            if self
                .pending
                .as_ref()
                .is_some_and(|p| matches!(p.action, Action::Login(_)))
            {
                self.pending = None;
            }
            return None;
        };
        self.pending = None;
        self.session = Arc::new(());
        Some(permission.slot)
    }

    #[must_use = "clear the revoked credential in the device adapter"]
    pub fn device_revoked(&mut self, lease: &Lease, now: Instant) -> Option<Slot> {
        if !self.current(lease, now) || !matches!(lease.slot.authority, Authority::Iris(_)) {
            return None;
        }
        self.logout()
    }
}

impl Identity {
    fn changed(self, action: Action) -> Result<Methods, Error> {
        match (self.methods, action) {
            (Methods::Only(p), Action::Bind(q)) if p != q => Ok(Methods::Both),
            (_, Action::Bind(_)) => Err(Error::AlreadyBound),
            (Methods::Both, Action::Unbind(p)) => Ok(Methods::Only(p.other())),
            (Methods::Only(p), Action::Unbind(q)) if p == q => Err(Error::LastProvider),
            (_, Action::Unbind(_)) => Err(Error::NotBound),
            _ => Err(Error::WrongTarget),
        }
    }
}
