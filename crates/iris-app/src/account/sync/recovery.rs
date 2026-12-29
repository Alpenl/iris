//! Local application of a reviewed, complete snapshot. No transport, login,
//! decryption or database work happens outside the owning adapters.
use super::{
    Account, Category, Decision, Id, Key, Lease, LocalRow, Preview, PreviewError, RemoteRow, Row,
    Stamp, Value,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Weak},
    time::Instant,
};

/// A conflict without a choice keeps both candidates. Retaining an edit
/// against a newer base is a new operation, not a retry of its old ID.
#[derive(Clone, Copy)]
pub enum Resolution {
    Local {
        change: Id,
    },
    Remote,
    /// A new immutable bookmark or list produced by the field comparison.
    Combined {
        change: Id,
        value: Value,
    },
}

pub struct Merged {
    pub local: LocalRow,
    pub alternate: Option<RemoteRow>,
    /// Missing on this complete snapshot. Never treat absence as deletion.
    pub unpaired: bool,
}

fn adopt(row: RemoteRow) -> LocalRow {
    LocalRow {
        record: row.record,
        base: Some(row.revision),
        change: None,
    }
}

impl Row {
    fn merged(
        &self,
        choice: Option<Resolution>,
        used: &mut BTreeSet<Id>,
    ) -> Result<Merged, PreviewError> {
        let invalid = PreviewError::InconsistentRecord;
        if choice.is_some() && self.decision != Decision::Conflict {
            return Err(invalid);
        }
        let mut alternate = None;
        let local = match self.decision {
            Decision::Equivalent => self.remote.map(adopt).or(self.local).ok_or(invalid)?,
            Decision::TakeRemote => adopt(self.remote.ok_or(invalid)?),
            Decision::OfferLocal | Decision::Unpaired => self.local.ok_or(invalid)?,
            Decision::Conflict => {
                let mut left = self.local.ok_or(invalid)?;
                let right = self.remote.ok_or(invalid)?;
                match choice {
                    None => {
                        alternate = Some(right);
                        left
                    }
                    Some(Resolution::Remote) => adopt(right),
                    Some(
                        resolution @ (Resolution::Local { change }
                        | Resolution::Combined { change, .. }),
                    ) => {
                        if !used.insert(change) {
                            return Err(invalid);
                        }
                        if let Resolution::Combined { value, .. } = resolution {
                            if value.category() != self.key.category
                                || !matches!(value, Value::Bookmark(_) | Value::NamedList(_))
                                || left.record.value.is_none()
                                || right.record.value.is_none()
                                || [left.record.value, right.record.value].contains(&Some(value))
                            {
                                return Err(invalid);
                            }
                            left.record.value = Some(value);
                        }
                        left.base = Some(right.revision);
                        left.change = Some(change);
                        left
                    }
                }
            }
        };
        Ok(Merged {
            local,
            alternate,
            unpaired: self.decision == Decision::Unpaired,
        })
    }
}

/// Session-bound permission to continue from this confirmed snapshot.
/// It is never stored with a database backup or restored as a credential.
pub struct Cursor {
    lease: Lease,
    scope: Weak<()>,
    local: Stamp,
    remote: Stamp,
    selected: BTreeSet<Category>,
}

impl Cursor {
    pub fn resume(
        &self,
        account: &Account,
        current: Stamp,
        categories: &[Category],
        now: Instant,
    ) -> Result<Stamp, PreviewError> {
        if self.scope.strong_count() == 0
            || !account.current(&self.lease, now)
            || current != self.local
            || self.selected != BTreeSet::from_iter(categories.iter().copied())
        {
            return Err(PreviewError::Stale);
        }
        Ok(self.remote)
    }
}

impl Preview {
    /// Commit all selected business rows, alternatives, change IDs and the
    /// observed remote revision together. The writer returns its new local
    /// revision only after durable success. Failure leaves the outbox intact.
    pub fn merge(
        self,
        account: &mut Account,
        local: Stamp,
        remote: Stamp,
        now: Instant,
        choices: &[(Key, Resolution)],
        commit: impl FnOnce(&[Merged]) -> Option<Id>,
    ) -> Result<Cursor, PreviewError> {
        self.verify(account, local, remote, now)?;
        let mut decisions = BTreeMap::new();
        for &(key, choice) in choices {
            if decisions.insert(key, choice).is_some() {
                return Err(PreviewError::InconsistentRecord);
            }
        }
        let mut used = self.changes;
        if let Some(pending) = account.outbox.pending.get(&local.space) {
            used.extend(pending.keys().copied());
        }
        let mut rows = Vec::with_capacity(self.summary.rows.len());
        for row in &self.summary.rows {
            rows.push(row.merged(decisions.remove(&row.key()), &mut used)?);
        }
        if !decisions.is_empty() {
            return Err(PreviewError::InconsistentRecord);
        }
        let revision = commit(&rows).ok_or(PreviewError::CommitFailed)?;
        // Mirror only the committed resolutions. A local or combined choice
        // creates a pending edit even if this device has never sent a batch.
        // Delivery still requires a fresh comparison and explicit approval.
        let pending = account.outbox.pending.entry(local.space).or_default();
        for (row, next) in self.summary.rows.iter().zip(&rows) {
            let previous = row.local.and_then(|edit| edit.change);
            if previous == next.local.change {
                continue;
            }
            if let Some(id) = previous {
                pending.remove(&id);
            }
            if let Some(change) = next.local.change {
                pending.insert(change, next.local);
            }
        }
        if pending.is_empty() {
            account.outbox.pending.remove(&local.space);
        }
        account.accepted_sync(remote);
        Ok(Cursor {
            lease: self.lease,
            scope: Arc::downgrade(&account.outbox.scope),
            local: Stamp { revision, ..local },
            remote,
            selected: self.summary.selected,
        })
    }
}
