//! One bookmark per selected local original and installed viewer build.
//! All database access goes through the current ordinary profile writer.
use super::{Profile, paragraph::Passage};
use crate::profile::ProfileClient;
use iris_base::{
    bounded_json, fs_util::new_file::checkpoint_digest, rt::CancelToken, text::hex_encode,
};
use iris_data::db::{Change, Collection, Database, DbError};
use serde::{Deserialize, Serialize};

#[cfg(test)]
mod tests;

const LIMIT: usize = 1024;

#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(deny_unknown_fields)]
pub(super) struct Place {
    page: [u8; 32],
    pub passage: Passage,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    original: [u8; 32],
    #[serde(deserialize_with = "Option::deserialize")]
    mark: Option<Place>,
}

#[derive(Clone, Copy)]
pub(in crate::ui::plugins::viewers) struct Slot {
    profile: Profile,
    original: [u8; 32],
    revision: Option<u64>,
    pub(super) mark: Option<Place>,
}

pub(super) enum Operation {
    Read,
    Replace(Option<Place>),
}

pub(in crate::ui::plugins::viewers) type Reply = Result<Slot, DbError>;

impl Slot {
    pub(in crate::ui::plugins::viewers) fn new(profile: Profile, original: [u8; 32]) -> Self {
        Self {
            profile,
            original,
            revision: None,
            mark: None,
        }
    }

    fn key(&self) -> String {
        format!("viewer-passage/v1/{}", hex_encode(&self.original))
    }

    pub(super) fn owns(&self, profile: Profile, original: Option<[u8; 32]>) -> bool {
        self.profile == profile && original == Some(self.original)
    }

    pub(super) fn place(&self, locator: &str, passage: Passage) -> Place {
        Place {
            page: self.page(locator),
            passage,
        }
    }

    fn page(&self, locator: &str) -> [u8; 32] {
        checkpoint_digest(&[&self.original, locator.as_bytes()])
    }

    pub(super) fn on_page(&self, locator: &str) -> bool {
        self.mark.is_some_and(|m| m.page == self.page(locator))
    }

    fn apply(mut self, db: &mut Database<'_>, op: Operation, guard: &CancelToken) -> Reply {
        let live = || {
            if guard.is_cancelled() {
                Err(DbError::Stale)
            } else {
                Ok(())
            }
        };
        live()?;
        if (db.profile_id(), db.session_id()) != self.profile {
            return Err(DbError::Stale);
        }
        let key = self.key();
        match op {
            Operation::Read => {
                if let Some(row) = db.get(Collection::Progress, &key)? {
                    let value: Record = bounded_json::decode_exact(&row.value, LIMIT)
                        .map_err(|_| DbError::Corrupt)?;
                    if value.original != self.original
                        || value.mark.is_some_and(|m| !m.passage.valid())
                    {
                        return Err(DbError::Corrupt);
                    }
                    self.revision = Some(row.revision);
                    self.mark = value.mark;
                } else {
                    self.revision = None;
                    self.mark = None;
                }
            }
            Operation::Replace(mark) => {
                // Clearing retains a revision so an older window observing
                // absence cannot recreate a deliberately removed bookmark.
                let bytes = bounded_json::encode(
                    &Record {
                        original: self.original,
                        mark,
                    },
                    LIMIT,
                )
                .map_err(|_| DbError::Limit)?;
                self.revision = Some(db.commit_checked(
                    self.profile.1,
                    &[Change {
                        collection: Collection::Progress,
                        key: &key,
                        expected: self.revision,
                        value: &bytes,
                    }],
                    live,
                )?);
                self.mark = mark;
            }
        }
        Ok(self)
    }

    pub(super) async fn submit(
        self,
        client: ProfileClient,
        op: Operation,
        guard: CancelToken,
    ) -> Reply {
        if !client.persistent() || self.profile != (client.profile_id(), client.session_id()) {
            return Err(DbError::Stale);
        }
        client
            .submit(move |db| self.apply(db, op, &guard))
            .map_err(|_| DbError::Busy)?
            .recv()
            .await
            .map_err(|_| DbError::Stale)?
    }

    pub(in crate::ui::plugins::viewers) async fn read(
        self,
        client: ProfileClient,
        guard: CancelToken,
    ) -> Reply {
        self.submit(client, Operation::Read, guard).await
    }
}
