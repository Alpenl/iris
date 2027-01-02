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

fn adopt(r: RemoteRow) -> LocalRow {
    LocalRow {
        record: r.record,
        base: Some(r.revision),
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
            Decision::Equivalent => match self.remote {
                Some(remote) => adopt(remote),
                None => {
                    // A never-uploaded add followed by its removal has no
                    // remote effect. Retire the obsolete change on commit.
                    // Missing paired records still need reconciliation.
                    let mut retired = self.local.ok_or(invalid)?;
                    if retired.base.is_none() {
                        retired.change = None;
                    }
                    retired
                }
            },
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
        (self.scope.strong_count() != 0
            && account.current(&self.lease, now)
            && current == self.local
            && self.selected == BTreeSet::from_iter(categories.iter().copied()))
        .then_some(self.remote)
        .ok_or(PreviewError::Stale)
    }
}

impl Preview {
    /// Commit all selected business rows, alternatives, change IDs and the
    /// observed remote revision together.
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
        if choices
            .iter()
            .any(|&(k, c)| decisions.insert(k, c).is_some())
        {
            return Err(PreviewError::InconsistentRecord);
        }
        let mut used = self.changes;
        if let Some(p) = account.outbox.pending.get(&local.space) {
            used.extend(p.keys().copied());
        }
        let rows: Vec<_> = self
            .summary
            .rows
            .iter()
            .map(|r| r.merged(decisions.remove(&r.key()), &mut used))
            .collect::<Result<_, _>>()?;
        if !decisions.is_empty() {
            return Err(PreviewError::InconsistentRecord);
        }
        let revision = commit(&rows).ok_or(PreviewError::CommitFailed)?;
        account.outbox.record(
            local.space,
            self.summary
                .rows
                .iter()
                .zip(&rows)
                .filter_map(|(row, next)| {
                    let changed = row.local.map(|l| l.change) != Some(next.local.change);
                    let converged = matches!(
                        row.decision,
                        Decision::TakeRemote | Decision::Equivalent | Decision::Conflict
                    ) && next.local.change.is_none()
                        && next.alternate.is_none();
                    (changed || converged).then_some(next.local)
                }),
        );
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
