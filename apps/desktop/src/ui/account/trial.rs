//! Explicit dev-profile exercise. The palette owns the whole client until
//! Back or Close. Only the opening IDs cross the fixture boundary.
mod labels;
mod pending;
#[cfg(test)]
mod tests;
mod view;

pub(in crate::ui) use view::summary_card;

use crate::platform::credentials::CredentialVault;
use iris_app::account::{
    Account, Action, Authority, Error, External, Granted, Id, Identity, Local, Methods, Provider,
    Reply, Request, Response, Retention, Slot, Space, VaultError,
};
use iris_data::ProfileMode;
use std::time::{Duration, Instant};

use pending::Edits;

struct UnavailableVault;

impl CredentialVault for UnavailableVault {
    fn store(&self, _slot: Slot, _secret: &[u8]) -> Result<(), VaultError> {
        Err(VaultError::Unavailable)
    }

    fn load(&self, _slot: Slot) -> Result<Option<(Id, Vec<u8>)>, VaultError> {
        Err(VaultError::Unavailable)
    }

    fn remove_if_matches(&self, _slot: Slot) -> Result<bool, VaultError> {
        Err(VaultError::Unavailable)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::ui) enum Choice {
    Google,
    GitHub,
    SignOut,
    CancelLogin,
    ReturnLogin,
    SendEdit,
    ReturnEdit,
    Bind,
    Remove,
    GrantRepo,
    RevokeRepo,
    GrantSource,
    RevokeSource,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::ui) enum Outcome {
    SystemStored,
    SessionOnly,
    SignedOut,
    Revoked,
    LoginHeld,
    EditHeld,
    Committed,
    Rejected(Error),
}

const LIFETIME: Duration = Duration::from_secs(15 * 60);

fn id(value: u64) -> Id {
    Id::new(value).expect("synthetic IDs start at one")
}

fn provider_record(provider: Provider) -> (u64, &'static str) {
    match provider {
        Provider::Google => (10, "shared@example.invalid"),
        Provider::GitHub => (11, "shared@example.invalid"),
    }
}

// Deliberately discard the address at the adapter, including on bind.
fn subject(provider: Provider) -> Space {
    let (account, _) = provider_record(provider);
    Space {
        service: id(5),
        account: id(account),
        space: id(6),
    }
}

fn repository() -> External {
    External::PrivateRepository {
        installation: id(9),
        account: id(10),
        repository: id(11),
    }
}

fn source() -> External {
    External::Source {
        installation: id(9),
        account: id(10),
        service: id(5),
        endpoint: id(11),
    }
}

/// Holds no secrets and only returns responses to explicit local actions.
#[derive(Default)]
struct Service {
    calls: u64,
}

impl Service {
    fn answer(&mut self, request: &Request, now: Instant) -> Result<Reply, Error> {
        self.calls += 1;
        let grant = match request.action() {
            // A bind returns the other provider's existing owner too.
            // Account::finish_response must reject that mismatched space.
            Action::Login(provider) | Action::Bind(provider) => Granted::Iris(Identity {
                space: subject(provider),
                methods: Methods::Only(provider),
            }),
            Action::Authorize(key) => Granted::External(key),
            Action::Unbind(_) => return Err(Error::WrongTarget),
        };
        Ok(Reply {
            device: request.local().device,
            expires_at: now + LIFETIME,
            grant,
            credential: id(self.calls),
        })
    }
}

struct Exchange {
    request: Request,
    response: Response<Result<Reply, Error>>,
}

pub(in crate::ui) struct Client {
    account: Account,
    local: Local,
    opening: Id,
    service: Service,
    vault: Box<dyn CredentialVault>,
    late: Option<Exchange>,
    edits: Edits,
}

impl Client {
    pub(in crate::ui) fn new(profile: u64, session: u64) -> Option<Self> {
        Self::with_vault(profile, session, Box::new(UnavailableVault))
    }

    pub(in crate::ui) fn with_vault(
        profile: u64,
        session: u64,
        vault: Box<dyn CredentialVault>,
    ) -> Option<Self> {
        let local = Local {
            channel: id(1),
            profile: Id::new(profile)?,
            device: id(3),
        };
        let opening = Id::new(session)?;
        Some(Self {
            account: Account::for_profile(ProfileMode::Normal, local, opening, Some(id(5))),
            local,
            opening,
            service: Service::default(),
            vault,
            late: None,
            edits: Edits::default(),
        })
    }

    pub(in crate::ui) fn owns(&self, profile: u64, session: u64) -> bool {
        self.local.profile.get() == profile && self.opening.get() == session
    }

    fn granted(&self, target: External, now: Instant) -> bool {
        self.account
            .lease(Authority::External(target), now)
            .is_some()
    }

    pub(in crate::ui) fn allows(&self, choice: Choice, now: Instant) -> bool {
        use Choice::*;
        let signed = self.account.identity(now).is_some();
        match choice {
            Google | GitHub => !signed,
            SignOut | Bind | Remove => signed,
            CancelLogin => !signed && self.late.is_none(),
            ReturnLogin => self.late.is_some(),
            SendEdit => signed && !self.edits.waiting(),
            ReturnEdit => self.edits.waiting(),
            GrantRepo => !self.granted(repository(), now),
            RevokeRepo => self.granted(repository(), now),
            GrantSource => !self.granted(source(), now),
            RevokeSource => self.granted(source(), now),
        }
    }

    fn exchange(&mut self, action: Action, now: Instant) -> Result<Exchange, Error> {
        let request = self.account.begin(action, now, now + LIFETIME)?;
        if let Action::Login(provider) | Action::Bind(provider) = action {
            self.account.accept_callback(&request, provider, now)?;
        }
        let response = self
            .account
            .exchange(&request, now, |request| self.service.answer(request, now))?;
        Ok(Exchange { request, response })
    }

    fn finish(&mut self, exchange: Exchange, now: Instant) -> Result<Outcome, Error> {
        let vault = self.vault.as_ref();
        match self
            .account
            .finish_response(&exchange.request, exchange.response, now, |slot| {
                let token = format!("trial-opaque-credential-{}", slot.credential);
                vault.store(slot, token.as_bytes())
            })? {
            Retention::System => Ok(Outcome::SystemStored),
            Retention::SessionOnly => Ok(Outcome::SessionOnly),
        }
    }

    pub(in crate::ui) fn act(&mut self, choice: Choice, now: Instant) -> Outcome {
        if !self.allows(choice, now) {
            return Outcome::Rejected(Error::Stale);
        }
        self.perform(choice, now).unwrap_or_else(Outcome::Rejected)
    }

    fn perform(&mut self, choice: Choice, now: Instant) -> Result<Outcome, Error> {
        use Choice::*;
        let action = match choice {
            Google => Action::Login(Provider::Google),
            GitHub => Action::Login(Provider::GitHub),
            CancelLogin => {
                let login = self.exchange(Action::Login(Provider::Google), now)?;
                if !self.account.cancel(&login.request) {
                    return Err(Error::Stale);
                }
                self.late = Some(login);
                return Ok(Outcome::LoginHeld);
            }
            ReturnLogin => {
                let login = self.late.take().ok_or(Error::Stale)?;
                return self.finish(login, now);
            }
            SignOut => {
                let slot = self.account.logout().ok_or(Error::Stale)?;
                match self.vault.remove_if_matches(slot) {
                    Ok(_) | Err(VaultError::Unavailable) => return Ok(Outcome::SignedOut),
                    Err(VaultError::ChangedOrUnreadable) => return Err(Error::VaultConflict),
                }
            }
            Bind | Remove => {
                let identity = self.account.identity(now).ok_or(Error::SignInRequired)?;
                let Methods::Only(provider) = identity.methods else {
                    return Err(Error::WrongTarget);
                };
                if choice == Remove {
                    Action::Unbind(provider)
                } else {
                    Action::Bind(match provider {
                        Provider::Google => Provider::GitHub,
                        Provider::GitHub => Provider::Google,
                    })
                }
            }
            GrantRepo => Action::Authorize(repository()),
            GrantSource => Action::Authorize(source()),
            RevokeRepo | RevokeSource => {
                let key = if choice == RevokeRepo {
                    repository()
                } else {
                    source()
                };
                let slot = self.account.revoke(key).ok_or(Error::Stale)?;
                match self.vault.remove_if_matches(slot) {
                    Ok(_) | Err(VaultError::Unavailable) => return Ok(Outcome::Revoked),
                    Err(VaultError::ChangedOrUnreadable) => return Err(Error::VaultConflict),
                }
            }
            SendEdit => return self.send_edit(now),
            ReturnEdit => return self.receive_edit(now),
        };
        let exchange = self.exchange(action, now)?;
        self.finish(exchange, now)
    }
}
