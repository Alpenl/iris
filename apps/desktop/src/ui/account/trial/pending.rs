//! Each synthetic device has its own local transaction, cursor and outbox.
//! Reconnect always reads the recipient before retrying an uncertain write.
use super::{
    Authority, Client, Device, Error, Id, Instant, Outcome, Response, Space, id,
    records::{Body, DeviceKey, Document, Sealed},
    store::Pull,
};
use iris_app::account::sync::{
    Category, Cost, Coverage, Decision, Delivery, LocalRow, Preview, PreviewError, Quota, Receipt,
    RemoteRow, Resolution, Snapshot, Stamp, Summary, preview,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Only the local projection goes into the copy, including unresolved edits.
/// No service identity, credential, pending request or device key is serializable here.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ExportRow {
    document: Document,
    alternate: Option<Document>,
}

#[derive(Clone)]
pub(super) struct Item {
    pub doc: Document,
    pub base: Option<Id>,
    pub change: Option<Id>,
    pub alternate: Option<Document>,
}

impl Item {
    fn local(&self) -> LocalRow {
        LocalRow {
            record: self.doc.record(),
            base: self.base,
            change: self.change,
        }
    }
}

#[derive(Clone)]
pub(super) struct Replica {
    pub revision: Id,
    pub items: BTreeMap<Id, Item>,
    pub cursor: Option<Id>,
}

impl Default for Replica {
    fn default() -> Self {
        Self {
            revision: id(1),
            items: BTreeMap::new(),
            cursor: None,
        }
    }
}

#[derive(Default)]
pub(super) struct Edits {
    pub replicas: BTreeMap<Space, Replica>,
    pub selected: BTreeSet<Category>,
    pub review: Option<Review>,
    pub waiting: BTreeMap<Space, Pending>,
}

pub(super) struct Review {
    plan: Preview,
    remote: Stamp,
    rows: Vec<RemoteRow>,
    documents: BTreeMap<Id, Document>,
    bytes: BTreeMap<Id, u64>,
    pub quota: Quota,
    pub expired: bool,
}

pub(super) struct Pending {
    delivery: Delivery,
    remote: Stamp,
    response: Response<Result<Receipt, PreviewError>>,
}

#[derive(Clone, Copy)]
pub(super) enum Resolve {
    Retain,
    Local,
    Remote,
}

fn failure(error: PreviewError) -> Error {
    match error {
        PreviewError::Stale | PreviewError::WrongOwner => Error::Stale,
        _ => Error::Unavailable,
    }
}

impl Device {
    pub(super) fn space(&self, now: Instant) -> Result<Space, Error> {
        Ok(self
            .account
            .identity(now)
            .ok_or(Error::SignInRequired)?
            .space)
    }

    pub(super) fn key(&self, now: Instant) -> Result<&DeviceKey, Error> {
        let owner = self.space(now)?;
        self.unlocked
            .as_ref()
            .filter(|(s, _)| *s == owner)
            .map(|(_, k)| k)
            .ok_or(Error::Disabled)
    }

    pub(super) fn retained(&self, now: Instant) -> impl Iterator<Item = Space> {
        let active = self.space(now).ok();
        let owner = active.or_else(|| {
            self.retained_review
                .and_then(|(owner, expiry)| (now < expiry).then_some(owner))
        });
        self.edits
            .replicas
            .iter()
            .filter_map(move |(&space, replica)| {
                let owner = owner?;
                (owner.service == space.service
                    && owner.account == space.account
                    && space.space <= owner.space
                    && Some(space) != active
                    && !replica.items.is_empty())
                .then_some(space)
            })
    }

    pub(super) fn export(
        &self,
        space: Space,
        now: Instant,
        output: impl std::io::Write,
    ) -> Result<(), Error> {
        // A readable local copy does not require a remote unlock, quota or
        // connection. Never infer the owner from another device or snapshot.
        if self.space(now).ok() != Some(space) && !self.retained(now).any(|old| old == space) {
            return Err(Error::Disabled);
        }
        let replica = self.edits.replicas.get(&space).ok_or(Error::Disabled)?;
        if replica.items.is_empty() {
            return Err(Error::Disabled);
        }
        let rows = replica
            .items
            .values()
            .map(|item| ExportRow {
                document: item.doc.clone(),
                alternate: item.alternate.clone(),
            })
            .collect::<Vec<_>>();
        serde_json::to_writer(output, &rows).map_err(|_| Error::Unavailable)
    }

    pub(super) fn verify_export(&self, space: Space, now: Instant) -> Result<(), Error> {
        let mut stream = Vec::new();
        self.export(space, now, &mut stream)?;
        let rows: Vec<ExportRow> =
            serde_json::from_slice(&stream).map_err(|_| Error::Unavailable)?;
        let items = &self.edits.replicas[&space].items;
        if rows.len() != items.len()
            || !rows
                .iter()
                .zip(items.values())
                .all(|(copy, item)| copy.document == item.doc && copy.alternate == item.alternate)
        {
            return Err(Error::WrongTarget);
        }
        Ok(())
    }

    pub(super) fn stop(&mut self) {
        self.account.pause_sync();
        self.edits.review = None;
        self.edits.selected.clear();
    }

    pub(super) fn lock(&mut self) {
        self.stop();
        self.unlocked = None;
    }

    fn stamp(&self, space: Space) -> Result<Stamp, Error> {
        let replica = self.edits.replicas.get(&space).ok_or(Error::Disabled)?;
        Ok(Stamp {
            local: self.local,
            space,
            revision: replica.revision,
        })
    }

    pub(super) fn sample_edit(&mut self, now: Instant, remove: bool) -> Result<Outcome, Error> {
        let space = self.space(now)?;
        let first = self.local.device == id(3);
        let mut next = self
            .edits
            .replicas
            .get(&space)
            .cloned()
            .ok_or(Error::Disabled)?;
        next.revision = next.revision.checked_add(1).ok_or(Error::Unavailable)?;
        if remove {
            let item = next.items.get_mut(&id(11)).ok_or(Error::Stale)?;
            item.doc.body = Body::Favorite { present: false };
            item.change = Some(self.next_change()?);
        } else {
            if !next.items.is_empty() {
                return Err(Error::Stale);
            }
            for doc in Document::samples(first) {
                next.items.insert(
                    doc.object,
                    Item {
                        doc,
                        base: None,
                        change: Some(self.next_change()?),
                        alternate: None,
                    },
                );
            }
        }
        self.account.pause_sync();
        self.edits.review = None;
        self.edits.replicas.insert(space, next);
        Ok(Outcome::Edited)
    }

    fn compare(
        &self,
        remote: Stamp,
        incoming: &[RemoteRow],
        now: Instant,
    ) -> Result<Preview, Error> {
        let space = self.space(now)?;
        let local = self.stamp(space)?;
        let items = &self.edits.replicas[&space].items;
        let rows: Vec<_> = items.values().map(Item::local).collect();
        let selected: Vec<_> = self.edits.selected.iter().copied().collect();
        let lease = self
            .account
            .lease(Authority::Iris(space), now)
            .ok_or(Error::Stale)?;
        preview(
            &self.account,
            lease,
            &selected,
            Snapshot {
                stamp: local,
                rows: &rows,
                coverage: Coverage::Full,
            },
            Snapshot {
                stamp: remote,
                rows: incoming,
                coverage: Coverage::Full,
            },
            now,
        )
        .map_err(failure)
    }

    fn inspect(&self, pull: Pull, now: Instant) -> Result<Review, Error> {
        let space = self.space(now)?;
        let key = self.key(now)?;
        let remote = Stamp {
            local: self.local,
            space,
            revision: pull.revision,
        };
        let mut documents = BTreeMap::new();
        let mut bytes = BTreeMap::new();
        let mut rows = Vec::new();
        for entry in pull.rows {
            let doc = key.open(space, &entry)?;
            let record = doc.record();
            if let Some(item) = self.edits.replicas[&space].items.get(&entry.object) {
                let old = item.doc.record();
                if old.key != record.key || (old.value == record.value && item.doc != doc) {
                    return Err(Error::WrongTarget);
                }
            }
            if documents.insert(entry.object, doc).is_some() {
                return Err(Error::WrongTarget);
            }
            bytes.insert(entry.object, entry.active_bytes());
            rows.push(RemoteRow {
                record,
                revision: entry.revision,
            });
        }
        let plan = self.compare(remote, &rows, now)?;
        Ok(Review {
            plan,
            remote,
            rows,
            documents,
            bytes,
            quota: pull.quota,
            expired: pull.expired,
        })
    }

    pub(super) fn summary(&self, now: Instant) -> Option<(&Review, &Summary)> {
        let review = self.edits.review.as_ref()?;
        Some((review, review.plan.review(&self.account, now)?))
    }

    fn receive(&mut self, now: Instant) -> Result<Outcome, Error> {
        // The exercise may inject a canceled reply after a switch. Never
        // block B's transfers or bind that old reply to B's new request.
        let owner = self.space(now).ok();
        let pending = owner
            .and_then(|space| self.edits.waiting.remove(&space))
            .or_else(|| self.edits.waiting.pop_first().map(|(_, pending)| pending))
            .ok_or(Error::Stale)?;
        let space = self.space(now).map_err(|_| Error::Stale)?;
        let local = self.stamp(space).map_err(|_| Error::Stale)?;
        let replica = self.edits.replicas.get_mut(&space).ok_or(Error::Stale)?;
        let result = pending.delivery.acknowledge(
            &mut self.account,
            local,
            pending.remote,
            now,
            pending.response,
            |receipt| {
                let mut next = replica.clone();
                let Some(revision) = next.revision.checked_add(1) else {
                    return false;
                };
                next.revision = revision;
                for &change in &receipt.changes {
                    let Some(item) = next.items.values_mut().find(|v| v.change == Some(change))
                    else {
                        return false;
                    };
                    item.base = Some(receipt.revision);
                    item.change = None;
                }
                next.cursor = Some(receipt.revision);
                *replica = next;
                true
            },
        );
        match result {
            Ok(()) => Ok(Outcome::Committed),
            Err(PreviewError::RateLimited) => Ok(Outcome::RateLimited),
            Err(error) => Err(failure(error)),
        }
    }
}

impl Client {
    pub(super) fn preview(&mut self, now: Instant) -> Result<Outcome, Error> {
        self.active.edits.review = None;
        let space = self.active.space(now)?;
        self.active.key(now)?;
        let slot = self
            .active
            .access(&self.service, Authority::Iris(space), now)?;
        let cursor = self.active.edits.replicas[&space].cursor;
        let pull = self.service.pull(slot, cursor, now)?;
        self.active.edits.review = Some(self.active.inspect(pull, now)?);
        Ok(Outcome::Reviewed)
    }

    pub(super) fn receive_edit(&mut self, now: Instant) -> Result<Outcome, Error> {
        self.active.receive(now)
    }

    pub(super) fn confirm(&mut self, resolution: Resolve, now: Instant) -> Result<Outcome, Error> {
        let device = &mut self.active;
        let Review {
            plan,
            remote,
            rows,
            documents,
            bytes,
            quota,
            ..
        } = device.edits.review.take().ok_or(Error::Stale)?;
        let space = device.space(now)?;
        let slot = device.access(&self.service, Authority::Iris(space), now)?;
        let key = device.key(now)?.clone();
        let store = self.service.store(slot, now)?;
        let head = store.data.revision;
        if remote.revision != head || quota != store.quota() {
            return Err(Error::Stale);
        }
        let local = device.stamp(space)?;
        let summary = plan.review(&device.account, now).ok_or(Error::Stale)?;
        let mut choices = Vec::new();
        let conflicts = summary.conflicts();
        if let Some(row) = summary
            .rows
            .iter()
            .find(|r| r.decision == Decision::Conflict)
        {
            match resolution {
                Resolve::Local => choices.push((
                    row.key(),
                    Resolution::Local {
                        change: device.next_change()?,
                    },
                )),
                Resolve::Remote => choices.push((row.key(), Resolution::Remote)),
                Resolve::Retain => {}
            }
        }
        let unresolved = conflicts > choices.len();
        let replica = device.edits.replicas.get_mut(&space).ok_or(Error::Stale)?;
        plan.merge(
            &mut device.account,
            local,
            remote,
            now,
            &choices,
            |merged| {
                let mut next = replica.clone();
                next.revision = next.revision.checked_add(1)?;
                for row in merged {
                    let id = row.local.record.key.id;
                    let doc = next
                        .items
                        .get(&id)
                        .map(|i| &i.doc)
                        .filter(|d| d.record() == row.local.record)
                        .or_else(|| {
                            documents
                                .get(&id)
                                .filter(|d| d.record() == row.local.record)
                        })?
                        .clone();
                    let alternate = if row.alternate.is_some() {
                        Some(documents.get(&id)?.clone())
                    } else {
                        None
                    };
                    next.items.insert(
                        id,
                        Item {
                            doc,
                            base: row.local.base,
                            change: row.local.change,
                            alternate,
                        },
                    );
                }
                next.cursor = Some(head);
                *replica = next;
                Some(replica.revision)
            },
        )
        .map_err(failure)?;

        // Use the just-committed rows and the same reviewed remote revision.
        // No implicit retry if the transaction, scope or recipient changes.
        let local = device.stamp(space)?;
        let plan = device.compare(remote, &rows, now)?;
        let mut sealed = BTreeMap::<Id, Sealed>::new();
        let mut costs = Vec::new();
        for row in &plan.review(&device.account, now).ok_or(Error::Stale)?.rows {
            if row.decision != Decision::OfferLocal {
                continue;
            }
            let item = &device.edits.replicas[&space].items[&row.key().id];
            let change = item.change.ok_or(Error::Stale)?;
            let payload = key.seal(
                space,
                device.local.device,
                &item.doc,
                item.base,
                change,
                head.checked_add(1).ok_or(Error::Unavailable)?,
            )?;
            costs.push(Cost {
                change,
                previous: bytes.get(&item.doc.object).copied().unwrap_or(0),
                next: payload.active_bytes(),
            });
            sealed.insert(change, payload);
        }
        if sealed.is_empty() {
            return Ok(if unresolved {
                Outcome::Preserved
            } else {
                Outcome::Merged
            });
        }
        let batch =
            match plan.confirm_pending(&mut device.account, local, remote, now, quota, &costs) {
                Ok(batch) => batch,
                Err(PreviewError::OverQuota) => return Ok(Outcome::AtLimit),
                Err(error) => return Err(failure(error)),
            };
        let (delivery, response) = batch
            .dispatch(&device.account, local, remote, now, |authorized, ids| {
                if authorized != slot {
                    return Err(PreviewError::WrongOwner);
                }
                let changes = ids
                    .iter()
                    .map(|id| sealed.remove(id).ok_or(PreviewError::InconsistentRecord))
                    .collect::<Result<Vec<_>, _>>()?;
                self.service.submit(authorized, head, changes, now)
            })
            .map_err(failure)?;
        device.edits.waiting.insert(
            space,
            Pending {
                delivery,
                remote,
                response,
            },
        );
        Ok(Outcome::EditHeld)
    }
}
