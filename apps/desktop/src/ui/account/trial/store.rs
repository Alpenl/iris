//! An in-process test recipient. It handles authenticated opaque changes,
//! never a document, key or plaintext lookup. No deployment or transport.
use super::{Authority, Error, Id, Instant, Service, Slot, Space, id, records::Sealed};
use iris_app::account::sync::{PreviewError, Quota, Receipt};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

const PAGE: usize = 2;
pub(super) const LIMIT: u64 = 10 * 1024 * 1024;
const RETENTION: Duration = Duration::from_secs(30 * 86_400);
const MAX_HISTORY: usize = 128;

#[derive(Clone)]
pub(super) struct Snapshot {
    pub revision: Id,
    pub rows: BTreeMap<Id, Sealed>,
}

pub(super) struct Store {
    // Device approvals and the journal live outside restorable data.
    pub devices: BTreeSet<Id>,
    pub data: Snapshot,
    pub limit: u64,
    pub recovery: ring::digest::Digest,
    pub backup: Option<(Instant, Snapshot)>,
    history: Vec<(Instant, Vec<Sealed>)>,
}

impl Store {
    pub fn new(local: Id, recovery: ring::digest::Digest) -> Self {
        Self {
            data: Snapshot {
                revision: id(1),
                rows: BTreeMap::new(),
            },
            devices: BTreeSet::from([local]),
            limit: LIMIT,
            recovery,
            backup: None,
            history: Vec::new(),
        }
    }

    pub fn quota(&self) -> Quota {
        Quota {
            used: self.data.rows.values().map(Sealed::active_bytes).sum(),
            limit: self.limit,
        }
    }

    fn trim(&mut self, now: Instant) {
        self.history
            .retain(|(at, _)| now.saturating_duration_since(*at) < RETENTION);
        if self.history.len() > MAX_HISTORY {
            self.history.drain(..self.history.len() - MAX_HISTORY);
        }
        if !self.can_restore(now) {
            self.backup = None;
        }
    }

    pub fn can_restore(&self, now: Instant) -> bool {
        self.backup.as_ref().is_some_and(|(at, backup)| {
            now.saturating_duration_since(*at) < RETENTION && !self.expired(backup.revision)
        })
    }

    fn expired(&self, revision: Id) -> bool {
        revision > self.data.revision
            || revision < self.data.revision
                && self
                    .history
                    .first()
                    .is_none_or(|(_, rows)| rows[0].revision.get() > revision.get() + 1)
    }

    pub fn restore(&mut self, now: Instant) -> Result<(), Error> {
        self.trim(now);
        let (_, mut next) = self.backup.clone().ok_or(Error::Stale)?;
        for (_, batch) in &self.history {
            if batch[0].revision <= next.revision {
                continue;
            }
            if batch[0].revision.get() != next.revision.get() + 1 {
                return Err(Error::Stale);
            }
            next.rows
                .extend(batch.iter().map(|row| (row.object, row.clone())));
            next.revision = batch[0].revision;
        }
        if next.revision != self.data.revision || next.rows != self.data.rows {
            return Err(Error::Stale);
        }
        self.data = next;
        Ok(())
    }

    pub fn put(
        &mut self,
        base: Id,
        changes: Vec<Sealed>,
        now: Instant,
        limited: bool,
    ) -> Result<Receipt, PreviewError> {
        self.trim(now);
        let invalid = PreviewError::InconsistentRecord;
        let mut objects = BTreeSet::new();
        let mut unique = BTreeSet::new();
        if changes.is_empty()
            || changes.len() > 4
            || changes
                .iter()
                .any(|row| !objects.insert(row.object) || !unique.insert(row.change))
        {
            return Err(invalid);
        }
        let revision = base.checked_add(1).ok_or(invalid)?;
        let ids = changes.iter().map(|row| row.change).collect();
        if self.data.revision != base {
            return if self
                .history
                .iter()
                .any(|(_, saved)| *saved == changes && saved[0].revision == revision)
            {
                Ok(Receipt {
                    revision,
                    changes: ids,
                })
            } else {
                Err(PreviewError::Stale)
            };
        }
        let mut quota = self.quota();
        for row in &changes {
            let stored = self.data.rows.get(&row.object);
            if row.revision != revision || row.base != stored.map(|v| v.revision) {
                return Err(PreviewError::Stale);
            }
            if self
                .history
                .iter()
                .flat_map(|(_, saved)| saved)
                .any(|v| v.change == row.change)
            {
                return Err(invalid);
            }
            let before = stored.map_or(0, Sealed::active_bytes);
            let after = row.active_bytes();
            // Existing receipts, retrieval, removals and key rotations
            // remain available during the simulated budget warning.
            if limited && after > before {
                return Err(PreviewError::RateLimited);
            }
            if !quota.can_replace(before, after) {
                return Err(PreviewError::OverQuota);
            }
            quota.used += after.saturating_sub(before);
        }
        self.data
            .rows
            .extend(changes.iter().map(|v| (v.object, v.clone())));
        self.data.revision = revision;
        self.history.push((now, changes));
        self.trim(now);
        Ok(Receipt {
            revision,
            changes: ids,
        })
    }
}

pub(super) struct Pull {
    pub revision: Id,
    pub quota: Quota,
    pub rows: Vec<Sealed>,
    pub expired: bool,
}

impl Service {
    pub(super) fn store(&mut self, slot: Slot, now: Instant) -> Result<&mut Store, Error> {
        let Authority::Iris(space) = slot.authority else {
            return Err(Error::WrongTarget);
        };
        if !self.authorized(slot, now) {
            return Err(Error::Stale);
        }
        let store = self.spaces.get_mut(&space).ok_or(Error::Disabled)?;
        if !store.devices.contains(&slot.local.device) {
            return Err(Error::Disabled);
        }
        store.trim(now);
        Ok(store)
    }

    pub(super) fn pull(
        &mut self,
        slot: Slot,
        cursor: Option<Id>,
        now: Instant,
    ) -> Result<Pull, Error> {
        let store = self.store(slot, now)?;
        // The exercise always compares a full set. A cursor outside the
        // retained window cannot stand in for any part of that set.
        let mut pull = Pull {
            revision: store.data.revision,
            rows: vec![],
            quota: store.quota(),
            expired: cursor.is_some_and(|r| store.expired(r)),
        };
        let mut offset = 0;
        loop {
            self.calls += 1;
            let data = &self.store(slot, now)?.data;
            if data.revision != pull.revision || data.rows.len() > 4 {
                return Err(Error::Stale);
            }
            pull.rows
                .extend(data.rows.values().skip(offset).take(PAGE).cloned());
            offset += PAGE;
            if offset >= data.rows.len() {
                break;
            }
        }
        Ok(pull)
    }

    pub(super) fn submit(
        &mut self,
        slot: Slot,
        base: Id,
        changes: Vec<Sealed>,
        now: Instant,
    ) -> Result<Receipt, PreviewError> {
        if changes.iter().any(|row| row.sender != slot.local.device) {
            return Err(PreviewError::WrongOwner);
        }
        self.calls += 1;
        let limited = self.constrained(now);
        self.store(slot, now)
            .map_err(|_| PreviewError::WrongOwner)?
            .put(base, changes, now, limited)
    }

    pub(super) fn remove_space(&mut self, space: Space, close: bool) -> Result<(), Error> {
        let next = space.space.checked_add(1).ok_or(Error::Unavailable)?;
        self.revoke_in(space, None);
        self.spaces.remove(&space);
        if close && self.second_github_owner == Some(space.account) {
            self.second_github_owner = None;
        }
        self.owners.insert(space.account, (!close).then_some(next));
        Ok(())
    }
}
