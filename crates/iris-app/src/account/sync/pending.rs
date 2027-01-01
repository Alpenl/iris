//! Profile-local index of already recorded edits. There is no media, path,
//! persistence or transport here. A login alone cannot make a batch.
use super::{
    Account, Authority, Decision, Id, Lease, LocalRow, Preview, PreviewError, Quota, Row, Space,
    Stamp,
};
use crate::account::{Response, Slot};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Weak},
    time::Instant,
};

// An idempotent retry must still represent the exact reviewed edit.
type PendingEdits = BTreeMap<Id, LocalRow>;

/// The Account is bound to one profile, channel and device for its lifetime.
/// Each service/account/space keeps its own outstanding changes after logout.
#[derive(Default)]
pub(in crate::account) struct Outbox {
    pub(super) pending: BTreeMap<Space, PendingEdits>,
    pub(super) latest: BTreeMap<Space, Id>,
    pub(super) scope: Arc<()>,
}

impl Outbox {
    // A fresh offline edit supersedes the parked change to the same object
    // only after the owning profile commits it. Unselected rows stay parked.
    pub(super) fn record(&mut self, space: Space, rows: impl Iterator<Item = LocalRow>) {
        let mut replaced = BTreeSet::new();
        let mut next = PendingEdits::new();
        for row in rows {
            replaced.insert(row.record.key);
            if let Some(change) = row.change {
                next.insert(change, row);
            }
        }
        let pending = self.pending.entry(space).or_default();
        pending.retain(|_, row| !replaced.contains(&row.record.key));
        pending.append(&mut next);
        if pending.is_empty() {
            self.pending.remove(&space);
        }
    }
}

impl Account {
    /// Invalidate previews, deliveries and resumable work but keep parked IDs.
    /// A subsequent operation requires a fresh user-reviewed comparison.
    pub fn pause_sync(&mut self) {
        self.outbox.scope = Arc::new(());
    }

    // The durable local transaction changed the snapshot on which all
    // outstanding reviews, retries and cursors were based.
    pub(super) fn accepted_sync(&mut self, remote: Stamp) {
        self.pause_sync();
        self.outbox.latest.insert(remote.space, remote.revision);
    }

    /// A guest or an expired session must not see a previous user's counts.
    pub fn pending_count(&self, now: Instant) -> Option<usize> {
        let space = self.identity(now)?.space;
        Some(self.outbox.pending.get(&space).map_or(0, BTreeMap::len))
    }
}

/// One explicit approval of a particular comparison. Even for the same
/// account a fresh approval revokes the previous attempt.
pub struct Batch {
    local: Stamp,
    remote: Stamp,
    lease: Lease,
    approval: Weak<()>,
    ids: Vec<Id>,
}

/// Held by the originating adapter, never decoded from a service response.
pub struct Delivery(Batch);

/// The authenticated result of an atomic conditional write. The revision is
/// the server head *after* committing these changes, not the preview base.
pub struct Receipt {
    pub revision: Id,
    pub changes: Vec<Id>,
}

/// Authenticated active ciphertext sizes for this exact remote revision.
/// A tombstone occupies no active bytes. Do not budget unconfirmed savings.
#[derive(Clone, Copy)]
pub struct Cost {
    pub change: Id,
    pub previous: u64,
    pub next: u64,
}

impl Quota {
    fn eligible(
        self,
        offered: &BTreeMap<Id, &Row>,
        costs: &[Cost],
    ) -> Result<Vec<Id>, PreviewError> {
        let invalid = PreviewError::InconsistentRecord;
        let by_id: BTreeMap<_, _> = costs.iter().map(|cost| (cost.change, cost)).collect();
        if by_id.len() != offered.len() || costs.len() != offered.len() {
            return Err(invalid);
        }
        let mut remaining = self.used;
        let mut projected = self;
        let mut ids = Vec::new();
        for (&id, row) in offered {
            let cost = by_id.get(&id).ok_or(invalid)?;
            if (cost.previous != 0) != row.remote.is_some_and(|r| r.record.value.is_some())
                || (cost.next != 0) != row.local.is_some_and(|r| r.record.value.is_some())
            {
                return Err(invalid);
            }
            remaining = remaining.checked_sub(cost.previous).ok_or(invalid)?;
            if projected.can_replace(cost.previous, cost.next) {
                projected.used += cost.next.saturating_sub(cost.previous);
                ids.push(id);
            }
        }
        Ok(ids)
    }
}

impl Preview {
    /// Only selected, unambiguous local edits with an existing change ID
    /// qualify. Unpaired records, conflicts and unrelated pending IDs stay put.
    pub fn confirm_pending(
        self,
        account: &mut Account,
        local: Stamp,
        remote: Stamp,
        now: Instant,
        quota: Quota,
        costs: &[Cost],
    ) -> Result<Batch, PreviewError> {
        self.verify(account, local, remote, now)?;
        let offered: BTreeMap<_, _> = self
            .summary
            .rows
            .iter()
            .filter(|row| row.decision == Decision::OfferLocal)
            .filter_map(|row| Some((row.local?.change?, row)))
            .collect();
        if offered.is_empty() {
            return Err(PreviewError::NoPendingChanges);
        }
        let ids = quota.eligible(&offered, costs)?;
        // A malformed review must not cancel an earlier valid transfer.
        // A valid approval supersedes both prior transfers and earlier plans.
        account.pause_sync();
        account
            .outbox
            .record(local.space, offered.values().filter_map(|row| row.local));
        if ids.is_empty() {
            return Err(PreviewError::OverQuota);
        }
        Ok(Batch {
            local,
            remote,
            lease: self.lease,
            approval: Arc::downgrade(&account.outbox.scope),
            ids,
        })
    }
}

impl Batch {
    fn resolve(
        &self,
        account: &Account,
        local: Stamp,
        remote: Stamp,
        now: Instant,
    ) -> Result<Slot, PreviewError> {
        (self.local == local && self.remote == remote && self.approval.strong_count() != 0)
            .then(|| account.resolve(&self.lease, Authority::Iris(remote.space), now))
            .flatten()
            .filter(|slot| slot.local == local.local)
            .ok_or(PreviewError::Stale)
    }

    /// Resolve the opaque credential slot only at the trusted adapter.
    pub fn dispatch<T>(
        self,
        account: &Account,
        local: Stamp,
        remote: Stamp,
        now: Instant,
        send: impl FnOnce(Slot, &[Id]) -> T,
    ) -> Result<(Delivery, Response<T>), PreviewError> {
        let slot = self.resolve(account, local, remote, now)?;
        let (origin, value) = (self.approval.clone(), send(slot, &self.ids));
        Ok((Delivery(self), Response { origin, value }))
    }
}

impl Delivery {
    /// The authenticated acknowledgement must identify this exact ordered
    /// batch and its original snapshot. Clear IDs only after local commit.
    pub fn acknowledge(
        self,
        account: &mut Account,
        local: Stamp,
        remote: Stamp,
        now: Instant,
        response: Response<Result<Receipt, PreviewError>>,
        commit: impl FnOnce(&Receipt) -> bool,
    ) -> Result<(), PreviewError> {
        self.0.resolve(account, local, remote, now)?;
        if !response.origin.ptr_eq(&self.0.approval) {
            return Err(PreviewError::Stale);
        }
        let received = response.value?;
        if received.revision <= remote.revision {
            return Err(PreviewError::Stale);
        }
        if received.changes != self.0.ids {
            return Err(PreviewError::InconsistentRecord);
        }
        let pending = account
            .outbox
            .pending
            .get_mut(&local.space)
            .ok_or(PreviewError::Stale)?;
        if !commit(&received) {
            return Err(PreviewError::CommitFailed);
        }
        for id in &received.changes {
            pending.remove(id);
        }
        if pending.is_empty() {
            account.outbox.pending.remove(&local.space);
        }
        account.accepted_sync(Stamp {
            revision: received.revision,
            ..remote
        });
        Ok(())
    }
}
