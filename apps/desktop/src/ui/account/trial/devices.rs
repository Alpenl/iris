//! Explicit, synthetic device hand-off. Only the simulated user's copy
//! and the unlocked endpoints hold a key. A storage snapshot holds neither.
use super::*;
use iris_base::net::http_auth::SecretString;
use ring::digest::{Digest, SHA256, digest};

#[derive(Clone)]
pub(super) struct Recovery {
    owner: Space,
    // This copy belongs to the simulated user. The device where it was
    // issued can present it again. Another device needs a separate hand-off.
    pub(super) issued_on: Id,
    code: SecretString,
    key: DeviceKey,
}

impl Recovery {
    fn new(owner: Space, issued_on: Id, key: &DeviceKey) -> Result<Self, Error> {
        Ok(Self {
            owner,
            issued_on,
            code: auth::random()?,
            key: key.clone(),
        })
    }

    fn fingerprint(&self) -> Digest {
        digest(&SHA256, self.code.expose().as_bytes())
    }
}

impl Device {
    fn unlock(&mut self, space: Space, key: DeviceKey) {
        self.stop();
        self.unlocked = Some((space, key));
        self.edits.replicas.entry(space).or_default();
    }

    pub(super) fn clear_stale_access(
        &mut self,
        service: &Service,
        now: Instant,
    ) -> Result<(), Error> {
        let Ok(space) = self.space(now) else {
            self.lock();
            self.tickets
                .retain(|slot| !matches!(slot.authority, Authority::Iris(_)));
            self.vault
                .logout(&mut self.account)
                .map_err(|_| Error::VaultConflict)?;
            return Ok(());
        };
        let authority = Authority::Iris(space);
        let lease = self.account.lease(authority, now).ok_or(Error::Stale)?;
        let slot = self
            .account
            .resolve(&lease, authority, now)
            .ok_or(Error::Stale)?;
        if !service.authorized(slot, now) {
            self.lock();
            if let Some(slot) = self.account.device_revoked(&lease, now) {
                self.tickets.retain(|ticket| **ticket != slot);
                self.vault
                    .remove_slot(slot)
                    .map_err(|_| Error::VaultConflict)?;
            }
        }
        Ok(())
    }
}

impl Client {
    pub(super) fn create(&mut self, now: Instant) -> Result<Outcome, Error> {
        let space = self.active.space(now)?;
        self.active
            .access(&self.service, Authority::Iris(space), now)?;
        if self.service.spaces.contains_key(&space) {
            return Err(Error::Stale);
        }
        self.service.calls += 1;
        if self.service.constrained(now) {
            return Ok(Outcome::NewSpacePaused);
        }
        let key = DeviceKey::new()?;
        let copy = Recovery::new(space, self.active.local.device, &key)?;
        self.service.spaces.insert(
            space,
            Store::new(self.active.local.device, copy.fingerprint()),
        );
        self.recovery.insert(space, copy);
        self.active.unlock(space, key);
        Ok(Outcome::Created)
    }

    pub(super) fn recover(&mut self, copy: Recovery, now: Instant) -> Result<Outcome, Error> {
        let space = self.active.space(now)?;
        self.active
            .access(&self.service, Authority::Iris(space), now)?;
        let store = self.service.spaces.get_mut(&space).ok_or(Error::Disabled)?;
        if space != copy.owner || store.recovery.as_ref() != copy.fingerprint().as_ref() {
            return Err(Error::Stale);
        }
        let replacement = Recovery::new(space, self.active.local.device, &copy.key)?;
        self.service.calls += 1;
        store.recovery = replacement.fingerprint();
        store.devices.insert(self.active.local.device);
        self.recovery.insert(space, replacement);
        self.active.unlock(space, copy.key);
        Ok(Outcome::Recovered)
    }

    pub(super) fn approve_peer(&mut self, now: Instant) -> Result<Outcome, Error> {
        let space = self.active.space(now)?;
        let slot = self
            .active
            .access(&self.service, Authority::Iris(space), now)?;
        let key = self.active.key(now)?.clone();
        self.other
            .access(&self.service, Authority::Iris(space), now)?;
        self.service
            .store(slot, now)?
            .devices
            .insert(self.other.local.device);
        self.service.calls += 1;
        self.other.unlock(space, key);
        Ok(Outcome::Approved)
    }

    pub(super) fn revoke_peer(&mut self, now: Instant) -> Result<Outcome, Error> {
        let space = self.active.reauthenticate(&mut self.service, now)?;
        let slot = self
            .active
            .access(&self.service, Authority::Iris(space), now)?;
        let old = self.active.key(now)?.clone();
        let peer = self.other.local.device;
        let limited = self.service.constrained(now);
        let store = self.service.store(slot, now)?;
        if !store.devices.contains(&peer) {
            return Err(Error::Stale);
        }

        // Prepare all replacements before invalidating any key. A corrupt
        // sample cannot be overwritten or cause a partial change of owner.
        let next = DeviceKey::new()?;
        let copy = Recovery::new(space, self.active.local.device, &next)?;
        let head = store.data.revision;
        let revision = head.checked_add(1).ok_or(Error::Unavailable)?;
        let mut changes = Vec::new();
        for row in store.data.rows.values() {
            let doc = old.open(space, row)?;
            changes.push(next.seal(
                space,
                self.active.local.device,
                &doc,
                Some(row.revision),
                self.active.next_change()?,
                revision,
            )?);
        }
        if !changes.is_empty() {
            store
                .put(head, changes, now, limited)
                .map_err(|_| Error::Unavailable)?;
        }
        store.devices.remove(&peer);
        store.recovery = copy.fingerprint();
        self.recovery.insert(space, copy);
        self.active.unlock(space, next);
        self.service.revoke_in(space, Some(peer));
        Ok(Outcome::DeviceRevoked)
    }

    pub(super) fn remove(&mut self, close: bool, now: Instant) -> Result<Outcome, Error> {
        let space = self.active.reauthenticate(&mut self.service, now)?;
        self.service.remove_space(space, close)?;
        self.recovery.remove(&space);
        self.active.clear_stale_access(&self.service, now)?;
        self.active.retained_review = Some((space, now + LIFETIME));
        Ok(if close {
            Outcome::AccountRemoved
        } else {
            Outcome::Cleared
        })
    }

    pub(super) fn checkpoint(&mut self, choice: Choice, now: Instant) -> Result<Outcome, Error> {
        let space = self.active.space(now)?;
        let slot = self
            .active
            .access(&self.service, Authority::Iris(space), now)?;
        self.service.calls += 1;
        let store = self.service.store(slot, now)?;
        let outcome = match choice {
            Choice::Backup => {
                store.backup = Some((now, store.data.clone()));
                Outcome::BackedUp
            }
            Choice::Restore => {
                store.restore(now)?;
                Outcome::Restored
            }
            Choice::Limit => {
                store.limit = store.quota().used;
                Outcome::AtLimit
            }
            Choice::LiftLimit => {
                store.limit = store::LIMIT;
                Outcome::LimitLifted
            }
            _ => return Err(Error::WrongTarget),
        };
        self.active.edits.review = None;
        Ok(outcome)
    }
}
