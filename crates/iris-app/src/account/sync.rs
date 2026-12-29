//! First merge and full recheck after a cursor expires. All comparisons
//! happen locally. A preview is neither a transport payload nor a grant to
//! enable sync, unlock a device, clear an outbox or delete a user's files.
use super::{Account, Authority, Id, Lease, Local, Space};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    Favorite,
    Bookmark,
    NamedList,
    Progress,
}

/// A stable, previously paired object ID. The adapter supplies a new
/// identity for different edits of the same media.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub category: Category,
    pub id: Id,
}

/// Bookmark/list handles identify immutable local content, not a path or
/// an index into a mutable playlist. Different list entries remain distinct.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Value {
    Favorite,
    Bookmark(Id),
    NamedList(Id),
    Progress { session: Id, millis: u64 },
}

impl Value {
    fn category(self) -> Category {
        match self {
            Self::Favorite => Category::Favorite,
            Self::Bookmark(_) => Category::Bookmark,
            Self::NamedList(_) => Category::NamedList,
            Self::Progress { .. } => Category::Progress,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Record {
    pub key: Key,
    /// None is an explicit tombstone. A missing row is never a deletion.
    pub value: Option<Value>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LocalRow {
    pub record: Record,
    /// The remote revision this edit was based on, or None for a new record.
    pub base: Option<Id>,
    /// A pending change ID from the local transaction, absent for clean rows.
    pub change: Option<Id>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct RemoteRow {
    pub record: Record,
    pub revision: Id,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub local: Local,
    pub space: Space,
    pub revision: Id,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Coverage {
    Full,
    Partial,
    CursorExpired,
}

#[derive(Clone, Copy)]
pub struct Snapshot<'a, T> {
    /// Captured with the local transaction or the original pull request.
    /// Do not relabel an old response with the currently displayed account.
    pub stamp: Stamp,
    pub rows: &'a [T],
    pub coverage: Coverage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewError {
    WrongOwner,
    FullSnapshotRequired,
    EmptySelection,
    InconsistentRecord,
    Stale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Equivalent,
    OfferLocal,
    TakeRemote,
    /// Keep both revisions available for a user decision.
    Conflict,
    /// Previously paired but absent on this snapshot. Never auto-recreate.
    Unpaired,
}

pub struct Row {
    key: Key,
    pub local: Option<LocalRow>,
    pub remote: Option<RemoteRow>,
    pub decision: Decision,
}

impl Row {
    pub fn key(&self) -> Key {
        self.key
    }
}

fn compare(local: Option<LocalRow>, remote: Option<RemoteRow>) -> Result<Decision, PreviewError> {
    use Decision::*;
    let decision = match (local, remote) {
        (None, Some(b)) if b.record.value.is_some() => TakeRemote,
        (Some(a), None) if a.record.value.is_some() => {
            if a.base.is_some() {
                Unpaired
            } else {
                OfferLocal
            }
        }
        (Some(a), Some(b)) if a.record.value != b.record.value => {
            let same_base = a.base == Some(b.revision);
            if same_base && a.change.is_none() {
                return Err(PreviewError::InconsistentRecord);
            }
            if matches!(
                (a.record.value, b.record.value),
                (Some(Value::Progress { session: left, .. }), Some(Value::Progress { session: right, .. })) if left != right
            ) {
                // A deliberate rewatch must never lose to the larger timestamp.
                Conflict
            } else if same_base {
                OfferLocal
            } else if a.base.is_some() && a.change.is_none() {
                TakeRemote
            } else {
                Conflict
            }
        }
        _ => Equivalent,
    };
    Ok(decision)
}

fn index<T: Copy + Eq>(
    rows: &[T],
    record: impl Fn(T) -> Record,
) -> Result<BTreeMap<Key, T>, PreviewError> {
    let mut items = BTreeMap::new();
    for &row in rows {
        let Record { key, value } = record(row);
        if value.is_some_and(|v| v.category() != key.category)
            || items.insert(key, row).is_some_and(|old| old != row)
        {
            return Err(PreviewError::InconsistentRecord);
        }
    }
    Ok(items)
}

pub struct Preview {
    lease: Lease,
    local: Stamp,
    remote: Stamp,
    summary: Summary,
}

pub struct Summary {
    pub space: Space,
    pub selected: BTreeSet<Category>,
    pub local_count: usize,
    pub remote_count: usize,
    /// Distinct record keys outside the selected categories.
    pub omitted: usize,
    pub rows: Vec<Row>,
}

impl Summary {
    pub fn conflicts(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| row.decision == Decision::Conflict)
            .count()
    }
}

/// Accept only the still-live Iris lease used to acquire the snapshots.
/// A source or private repository credential cannot authorize this operation.
pub fn preview(
    account: &Account,
    lease: Lease,
    categories: &[Category],
    local: Snapshot<'_, LocalRow>,
    remote: Snapshot<'_, RemoteRow>,
    now: Instant,
) -> Result<Preview, PreviewError> {
    if account
        .resolve(&lease, Authority::Iris(local.stamp.space), now)
        .is_none_or(|slot| slot.local != local.stamp.local)
        || local.stamp.local != remote.stamp.local
        || local.stamp.space != remote.stamp.space
    {
        return Err(PreviewError::WrongOwner);
    }
    if local.coverage != Coverage::Full || remote.coverage != Coverage::Full {
        return Err(PreviewError::FullSnapshotRequired);
    }
    let selected = BTreeSet::from_iter(categories.iter().copied());
    if selected.is_empty() {
        return Err(PreviewError::EmptySelection);
    }
    let left = index(local.rows, |row| row.record)?;
    let right = index(remote.rows, |row| row.record)?;
    let mut changes = BTreeSet::new();
    if left
        .values()
        .filter_map(|r| r.change)
        .any(|change| !changes.insert(change))
    {
        return Err(PreviewError::InconsistentRecord);
    }
    let keys: BTreeSet<_> = left.keys().chain(right.keys()).copied().collect();
    let mut omitted = 0;
    let mut rows = Vec::new();
    for key in keys {
        if !selected.contains(&key.category) {
            omitted += 1;
            continue;
        }
        let local = left.get(&key).copied();
        let remote = right.get(&key).copied();
        rows.push(Row {
            key,
            local,
            remote,
            decision: compare(local, remote)?,
        });
    }
    Ok(Preview {
        lease,
        local: local.stamp,
        remote: remote.stamp,
        summary: Summary {
            space: local.stamp.space,
            selected,
            local_count: left.len(),
            remote_count: right.len(),
            omitted,
            rows,
        },
    })
}

impl Preview {
    /// Late UI draws must not reveal another profile's counts or positions.
    pub fn review<'a>(&'a self, account: &'a Account, now: Instant) -> Option<&'a Summary> {
        account.current(&self.lease, now).then_some(&self.summary)
    }

    /// After user review, consume this preview once and recheck both
    /// revisions at the local coordinator. Only expose selected decisions.
    pub fn confirm<T>(
        self,
        account: &Account,
        local: Stamp,
        remote: Stamp,
        now: Instant,
        apply: impl FnOnce(&[Row]) -> T,
    ) -> Result<T, PreviewError> {
        if !account.current(&self.lease, now) || local != self.local || remote != self.remote {
            return Err(PreviewError::Stale);
        }
        Ok(apply(&self.summary.rows))
    }
}

/// Service-supplied usage and ceiling in active ciphertext bytes. Reading,
/// exporting and reducing usage remain possible while over quota.
pub struct Quota {
    pub used: u64,
    pub limit: u64,
}

impl Quota {
    pub fn warn(&self) -> bool {
        self.used >= self.limit - self.limit / 5
    }
    pub fn can_replace(&self, previous: u64, next: u64) -> bool {
        previous <= self.used
            && (next <= previous || next - previous <= self.limit.saturating_sub(self.used))
    }
}
