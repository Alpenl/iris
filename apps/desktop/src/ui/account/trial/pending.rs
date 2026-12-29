//! A single synthetic favourite per account. Keep the original change ID
//! through a switch, but require another explicit review before retrying.
use super::{Authority, Client, Error, Id, Instant, Outcome, Response, Space, id};
use iris_app::account::sync::{
    Category, Cost, Coverage, Delivery, Key, LocalRow, PreviewError, Quota, Record, Snapshot,
    Stamp, Value, preview,
};
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Edits {
    changes: BTreeMap<Space, Id>,
    waiting: Option<Receipt>,
}

struct Receipt {
    stamp: Stamp,
    delivery: Delivery,
    response: Response<Vec<Id>>,
}

impl Edits {
    pub(super) fn waiting(&self) -> bool {
        self.waiting.is_some()
    }
}

fn failure(error: PreviewError) -> Error {
    match error {
        PreviewError::Stale | PreviewError::WrongOwner => Error::Stale,
        _ => Error::Unavailable,
    }
}

impl Client {
    pub(super) fn send_edit(&mut self, now: Instant) -> Result<Outcome, Error> {
        let space = self
            .account
            .identity(now)
            .ok_or(Error::SignInRequired)?
            .space;
        let authority = Authority::Iris(space);
        let lease = self.account.lease(authority, now).ok_or(Error::Stale)?;
        let change = *self
            .edits
            .changes
            .entry(space)
            .or_insert_with(|| id(self.service.calls + 1));
        let stamp = Stamp {
            local: self.local,
            space,
            revision: change,
        };
        let rows = [LocalRow {
            record: Record {
                key: Key {
                    category: Category::Favorite,
                    id: change,
                },
                value: Some(Value::Favorite),
            },
            base: None,
            change: Some(change),
        }];
        let plan = preview(
            &self.account,
            lease,
            &[Category::Favorite],
            Snapshot {
                stamp,
                rows: &rows,
                coverage: Coverage::Full,
            },
            Snapshot {
                stamp,
                rows: &[],
                coverage: Coverage::Full,
            },
            now,
        )
        .map_err(failure)?;
        let batch = plan
            .confirm_pending(
                &mut self.account,
                stamp,
                stamp,
                now,
                Quota { used: 0, limit: 1 },
                &[Cost {
                    change,
                    previous: 0,
                    next: 1,
                }],
            )
            .map_err(failure)?;
        let (delivery, response) = batch
            .dispatch(&self.account, stamp, stamp, now, |slot, ids| {
                self.service.calls += 1;
                if slot.local == self.local && slot.authority == authority {
                    ids.to_vec()
                } else {
                    Vec::new()
                }
            })
            .map_err(failure)?;
        self.edits.waiting = Some(Receipt {
            stamp,
            delivery,
            response,
        });
        Ok(Outcome::EditHeld)
    }

    pub(super) fn receive_edit(&mut self, now: Instant) -> Result<Outcome, Error> {
        let Receipt {
            stamp,
            delivery,
            response,
        } = self.edits.waiting.take().ok_or(Error::Stale)?;
        let changes = &mut self.edits.changes;
        delivery
            .acknowledge(&mut self.account, stamp, stamp, now, response, |ids| {
                if changes
                    .get(&stamp.space)
                    .is_some_and(|change| ids == [*change])
                {
                    changes.remove(&stamp.space);
                    true
                } else {
                    false
                }
            })
            .map_err(failure)?;
        Ok(Outcome::Committed)
    }
}
