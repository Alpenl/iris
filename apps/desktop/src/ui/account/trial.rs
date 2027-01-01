//! Explicit dev-profile exercise. The palette owns the two synthetic
//! endpoints, the user's recovery copies and the in-memory recipient.
//! Only the opening IDs cross the fixture boundary. Back or Close drops it.
mod auth;
mod devices;
mod labels;
mod pending;
mod records;
mod store;
#[cfg(test)]
mod tests;

use super::VaultAdapter;
use crate::platform::credentials::CredentialVault;
use auth::{Code, Exchange, Grant, Subject};
use devices::Recovery;
use iris_app::account::{
    Account, Action, Authority, Error, External, Granted, Id, Identity, Local, Methods, Provider,
    Reply, Request, Response, Retention, Slot, Space, VaultError, sync::Category,
};
use iris_data::ProfileMode;
pub(in crate::ui) use labels::{Choice, Outcome};
use pending::{Edits, Resolve};
use records::{CATEGORIES, DeviceKey};
use std::{
    collections::BTreeMap,
    rc::Rc,
    time::{Duration, Instant},
};
use store::Store;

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

#[derive(Default)]
struct Service {
    calls: u64,
    pressure_until: Option<Instant>,
    code: Option<Code>,
    grants: BTreeMap<Id, Grant>,
    owners: BTreeMap<Id, Option<Id>>,
    second_github_owner: Option<Id>,
    spaces: BTreeMap<Space, Store>,
}

impl Service {
    fn constrained(&self, now: Instant) -> bool {
        self.pressure_until.is_some_and(|until| now < until)
    }

    fn subject(&self, provider: Provider) -> Result<Space, Error> {
        let mut owner = subject(provider);
        if let Some(current) = self.owners.get(&owner.account) {
            owner.space = current.ok_or(Error::Disabled)?;
        }
        Ok(owner)
    }
}

struct Device {
    account: Account,
    offline: bool,
    // A fresh local review directly following clear/delete. Never restores
    // a cloud grant or carries over to a subsequent sign in.
    retained_review: Option<(Space, Instant)>,
    // In-process cancellation capabilities never carry a login secret.
    // Keep only the exact handle returned with each mock grant.
    tickets: Vec<Rc<Slot>>,
    withdrawals: Vec<Rc<Slot>>,
    local: Local,
    opening: Id,
    vault: VaultAdapter,
    unlocked: Option<(Space, DeviceKey)>,
    late: Option<Exchange>,
    edits: Edits,
    change: Id,
}

impl Device {
    fn new(local: Local, opening: Id, vault: Box<dyn CredentialVault>) -> Self {
        Self {
            offline: false,
            retained_review: None,
            tickets: Vec::new(),
            withdrawals: Vec::new(),
            account: Account::for_profile(ProfileMode::Normal, local, opening, Some(id(5))),
            local,
            opening,
            vault: VaultAdapter::new(vault),
            unlocked: None,
            late: None,
            edits: Edits::default(),
            change: local.device,
        }
    }

    fn next_change(&mut self) -> Result<Id, Error> {
        // The two synthetic devices have disjoint odd and even sequences.
        self.change = self.change.checked_add(2).ok_or(Error::Unavailable)?;
        Ok(self.change)
    }

    fn granted(&self, target: External, now: Instant) -> bool {
        self.account
            .lease(Authority::External(target), now)
            .is_some()
    }

    fn revoke(
        &mut self,
        service: &mut Service,
        target: Authority,
        now: Instant,
    ) -> Result<Outcome, Error> {
        let lease = self.account.lease(target, now).ok_or(Error::Stale)?;
        let slot = self
            .account
            .resolve(&lease, target, now)
            .ok_or(Error::Stale)?;
        let (result, outcome) = match target {
            Authority::Iris(_) => {
                self.lock();
                (self.vault.logout(&mut self.account), Outcome::SignedOut)
            }
            Authority::External(key) => {
                (self.vault.revoke(&mut self.account, key), Outcome::Revoked)
            }
        };
        let index = self
            .tickets
            .iter()
            .position(|issued| **issued == slot)
            .ok_or(Error::Stale)?;
        let ticket = self.tickets.swap_remove(index);
        let outcome = if self.offline {
            self.withdrawals.push(ticket);
            Outcome::WithdrawalPending
        } else {
            service.withdraw(&ticket)?;
            outcome
        };
        result.map_err(|_| Error::VaultConflict)?;
        Ok(outcome)
    }

    fn reconnect(&mut self, service: &mut Service, now: Instant) -> Result<Outcome, Error> {
        // Only the requested cancellations cross this boundary. Never
        // retransmit parked user work on reconnect or switch owner.
        while let Some(ticket) = self.withdrawals.last() {
            service.withdraw(ticket)?;
            self.withdrawals.pop();
        }
        self.offline = false;
        let signed = self.space(now).is_ok();
        if signed {
            service.calls += 1;
        }
        self.clear_stale_access(service, now)?;
        Ok(if signed && self.space(now).is_err() {
            Outcome::AccessLost
        } else {
            Outcome::Reconnected
        })
    }
}

pub(in crate::ui) struct Client {
    active: Device,
    other: Device,
    service: Service,
    recovery: BTreeMap<Space, Recovery>,
    confirmation: Option<Choice>,
}

impl Client {
    pub(in crate::ui) fn new(profile: u64, session: u64) -> Option<Self> {
        Self::with_vault(profile, session, Box::new(UnavailableVault))
    }

    fn with_vault(profile: u64, session: u64, vault: Box<dyn CredentialVault>) -> Option<Self> {
        let local = Local {
            channel: id(1),
            profile: Id::new(profile)?,
            device: id(3),
        };
        let opening = Id::new(session)?;
        Some(Self {
            active: Device::new(local, opening, vault),
            other: Device::new(
                Local {
                    device: id(4),
                    ..local
                },
                opening,
                Box::new(UnavailableVault),
            ),
            service: Service::default(),
            recovery: BTreeMap::new(),
            confirmation: None,
        })
    }

    pub(in crate::ui) fn owns(&self, profile: u64, session: u64) -> bool {
        self.active.local.profile.get() == profile && self.active.opening.get() == session
    }

    pub(in crate::ui) fn allows(&self, choice: Choice, now: Instant) -> bool {
        use Choice::*;
        let d = &self.active;
        if d.offline
            && !matches!(
                choice,
                SwitchDevice
                    | Reconnect
                    | SignOut
                    | RevokeRepo
                    | RevokeSource
                    | Samples
                    | RemoveFavorite
                    | ExportPreview
                    | RetainedPreview
            )
        {
            return false;
        }
        let owner = d.space(now).ok();
        let signed = owner.is_some();
        let open = d.key(now).is_ok();
        let store = owner.and_then(|s| self.service.spaces.get(&s));
        let replica = owner.and_then(|s| d.edits.replicas.get(&s));
        let idle = open && !owner.is_some_and(|s| d.edits.waiting.contains_key(&s));
        let reviewing = d.summary(now);
        if let Some(expected) = self.confirmation {
            return choice == Cancel || (signed && choice == expected);
        }
        match choice {
            Google | GitHub => !signed,
            LinkedLogin => !signed && self.service.second_github_owner.is_some(),
            LinkFree => d
                .account
                .identity(now)
                .is_some_and(|i| i.methods == Methods::Only(Provider::Google)),
            UnlinkFree => d
                .account
                .identity(now)
                .is_some_and(|i| i.methods == Methods::Both),
            SwitchDevice => true,
            Disconnect => {
                !d.offline && (signed || d.granted(repository(), now) || d.granted(source(), now))
            }
            Reconnect => d.offline,
            ExportPreview => replica.is_some_and(|replica| !replica.items.is_empty()),
            RetainedPreview => d.retained(now).next().is_some(),
            SignOut => signed,
            Bind | Remove => d
                .account
                .identity(now)
                .is_some_and(|i| matches!(i.methods, Methods::Only(_))),
            CancelLogin => !signed && d.late.is_none(),
            ReturnLogin => d.late.is_some(),
            GrantRepo => !d.granted(repository(), now),
            RevokeRepo | ReadRepo => d.granted(repository(), now),
            GrantSource => !d.granted(source(), now),
            RevokeSource | ReadSource => d.granted(source(), now),
            CreateSpace => signed && store.is_none(),
            Pressure => signed && !self.service.constrained(now),
            Recover | SupplyCode => {
                !open
                    && owner
                        .and_then(|space| self.recovery.get(&space))
                        .is_some_and(|copy| {
                            (copy.issued_on == d.local.device) == (choice == Recover)
                        })
            }
            ApprovePeer => {
                open && !self.other.offline
                    && self.other.space(now).ok() == owner
                    && self.other.key(now).is_err()
            }
            RevokePeer => {
                open && store.is_some_and(|s| s.devices.contains(&self.other.local.device))
            }
            Samples => idle && replica.is_some_and(|r| r.items.is_empty()),
            RemoveFavorite => {
                idle && replica.is_some_and(|r| {
                    r.items
                        .get(&id(11))
                        .is_some_and(|item| item.doc.record().value.is_some())
                })
            }
            SelectAll | Favorites | Lists | Bookmarks | Progress => idle,
            Preview => idle && !d.edits.selected.is_empty(),
            Confirm => idle && reviewing.is_some_and(|(_, s)| s.conflicts() == 0),
            KeepLocal | TakeRemote | KeepBoth => {
                idle && reviewing.is_some_and(|(_, s)| s.conflicts() > 0)
            }
            ReturnEdit => !d.edits.waiting.is_empty(),
            Pause => open && (d.edits.review.is_some() || !d.edits.selected.is_empty()),
            Backup => idle && store.is_some_and(|s| !s.data.rows.is_empty()),
            Restore => idle && store.is_some_and(|s| s.can_restore(now)),
            Limit => idle && store.is_some_and(|s| s.limit == store::LIMIT),
            LiftLimit => idle && store.is_some_and(|s| s.limit != store::LIMIT),
            Clear => store.is_some(),
            Close => signed,
            Cancel | ConfirmCode | ConfirmRevoke | ConfirmClear | ConfirmClose => false,
        }
    }

    pub(in crate::ui) fn act(&mut self, choice: Choice, now: Instant) -> Outcome {
        if !self.allows(choice, now) {
            return Outcome::Rejected(Error::Stale);
        }
        self.confirmation = None;
        self.perform(choice, now).unwrap_or_else(Outcome::Rejected)
    }

    fn perform(&mut self, choice: Choice, now: Instant) -> Result<Outcome, Error> {
        use Choice::*;
        let d = &mut self.active;
        let service = &mut self.service;
        let action = match choice {
            Google => Action::Login(Provider::Google),
            GitHub | LinkedLogin => Action::Login(Provider::GitHub),
            LinkFree => Action::Bind(Provider::GitHub),
            UnlinkFree => Action::Unbind(Provider::GitHub),
            SwitchDevice => {
                std::mem::swap(d, &mut self.other);
                if !d.offline {
                    d.clear_stale_access(service, now)?;
                }
                return Ok(Outcome::Switched);
            }
            Disconnect => {
                d.stop();
                // The sender loses unconfirmed replies, never its outbox.
                d.edits.waiting.clear();
                d.offline = true;
                return Ok(Outcome::Disconnected);
            }
            Reconnect => return d.reconnect(service, now),
            ExportPreview => {
                d.verify_export(d.space(now)?, now)?;
                return Ok(Outcome::ExportReady);
            }
            RetainedPreview => {
                for space in d.retained(now) {
                    d.verify_export(space, now)?;
                }
                return Ok(Outcome::RetainedReady);
            }
            CancelLogin => {
                let login = d.exchange(
                    service,
                    Action::Login(Provider::Google),
                    Subject::Primary,
                    now,
                )?;
                if !d.account.cancel(&login.request) {
                    return Err(Error::Stale);
                }
                service.grants.remove(&login.credential);
                d.late = Some(login);
                return Ok(Outcome::LoginHeld);
            }
            ReturnLogin => {
                let login = d.late.take().ok_or(Error::Stale)?;
                return d.finish(service, login, now);
            }
            SignOut => return d.revoke(service, Authority::Iris(d.space(now)?), now),
            Bind | Remove => {
                let identity = d.account.identity(now).ok_or(Error::SignInRequired)?;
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
            RevokeRepo | RevokeSource | ReadRepo | ReadSource => {
                let key = if matches!(choice, RevokeRepo | ReadRepo) {
                    repository()
                } else {
                    source()
                };
                let target = Authority::External(key);
                if matches!(choice, RevokeRepo | RevokeSource) {
                    return d.revoke(service, target, now);
                }
                d.access(service, target, now)?;
                service.calls += 1;
                return Ok(if choice == ReadRepo {
                    Outcome::RepoRead
                } else {
                    Outcome::SourceRead
                });
            }
            Pressure => {
                // Fixed short window for the in-process exercise only.
                service.pressure_until = Some(now + Duration::from_secs(30));
                return Ok(Outcome::BudgetWarning);
            }
            CreateSpace => return self.create(now),
            SupplyCode => {
                self.confirmation = Some(ConfirmCode);
                return Ok(Outcome::WarnCode);
            }
            Recover | ConfirmCode => {
                let copy = self
                    .recovery
                    .get(&d.space(now)?)
                    .ok_or(Error::Disabled)?
                    .clone();
                return self.recover(copy, now);
            }
            ApprovePeer => return self.approve_peer(now),
            Samples | RemoveFavorite => return d.sample_edit(now, choice == RemoveFavorite),
            SelectAll | Favorites | Lists | Bookmarks | Progress => {
                let selected = &mut d.edits.selected;
                if choice == SelectAll {
                    selected.extend(CATEGORIES);
                } else {
                    let category = match choice {
                        Favorites => Category::Favorite,
                        Lists => Category::NamedList,
                        Bookmarks => Category::Bookmark,
                        Progress => Category::Progress,
                        _ => return Err(Error::WrongTarget),
                    };
                    if !selected.insert(category) {
                        selected.remove(&category);
                    }
                }
                d.edits.review = None;
                return Ok(Outcome::Selected);
            }
            Preview => return self.preview(now),
            Confirm | KeepBoth => return self.confirm(Resolve::Retain, now),
            KeepLocal => return self.confirm(Resolve::Local, now),
            TakeRemote => return self.confirm(Resolve::Remote, now),
            ReturnEdit => return self.receive_edit(now),
            Pause => {
                d.stop();
                return Ok(Outcome::Paused);
            }
            Backup | Restore | Limit | LiftLimit => return self.checkpoint(choice, now),
            RevokePeer | Clear | Close => {
                let (expected, message) = match choice {
                    RevokePeer => (ConfirmRevoke, Outcome::WarnRevoke),
                    Clear => (ConfirmClear, Outcome::WarnClear),
                    Close => (ConfirmClose, Outcome::WarnClose),
                    _ => return Err(Error::WrongTarget),
                };
                self.confirmation = Some(expected);
                return Ok(message);
            }
            ConfirmRevoke => return self.revoke_peer(now),
            ConfirmClear | ConfirmClose => return self.remove(choice == ConfirmClose, now),
            Cancel => return Ok(Outcome::Cancelled),
        };
        if matches!(action, Action::Login(_)) {
            d.clear_stale_access(service, now)?;
        }
        let subject = if matches!(choice, LinkFree | LinkedLogin | UnlinkFree) {
            Subject::SecondGitHub
        } else {
            Subject::Primary
        };
        let exchange = d.exchange(service, action, subject, now)?;
        d.finish(service, exchange, now)
    }
}
