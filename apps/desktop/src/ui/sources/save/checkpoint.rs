//! One slot per explicitly reselected output, in the existing normal profile
//! writer. No directory scan or source contact on startup. The slot contains
//! a receipt only after the user explicitly asks to leave a paused transfer.
use crate::profile::ProfileClient;
use iris_app::download::DownloadError;
use iris_base::{
    fs_util::new_file::{FileCheckpoint, NewFile},
    rt::CancelToken,
};
use iris_data::db::{Change, Collection, Database, DbError};
use serde::{Deserialize, Serialize};
use std::{fmt::Write, time::Instant};

const FORMAT: u8 = 1;
const UNAVAILABLE: DownloadError = DownloadError::CheckpointUnavailable;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    format: u8,
    profile: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    receipt: Option<FileCheckpoint>,
}

pub(super) struct Slot {
    client: ProfileClient,
    key: String,
    revision: Option<u64>,
    saved: Option<FileCheckpoint>,
    token: CancelToken,
    expires: Instant,
}

impl Slot {
    /// Only after the user selects an exact leaf. A stale or unknown format
    /// is left untouched and cannot authorize reuse of any bytes.
    pub async fn load(
        client: ProfileClient,
        target: &NewFile,
        token: CancelToken,
        expires: Instant,
    ) -> Result<Self, DownloadError> {
        if !client.persistent() {
            return Err(UNAVAILABLE);
        }
        let mut key = String::from("download/1/");
        for byte in target.checkpoint_key() {
            write!(key, "{byte:02x}").map_err(|_| UNAVAILABLE)?;
        }
        let mut slot = Self {
            client,
            key,
            revision: None,
            saved: None,
            token,
            expires,
        };
        let key = slot.key.clone();
        let profile = slot.client.profile_id();
        let (revision, saved) = slot
            .run(move |db| {
                let Some(row) = db.get(Collection::Queue, &key)? else {
                    return Ok((None, None));
                };
                if row.value.len() > 4096 {
                    return Err(DbError::Limit);
                }
                let stored: Stored =
                    serde_json::from_slice(&row.value).map_err(|_| DbError::Corrupt)?;
                if stored.format != FORMAT || stored.profile != profile {
                    return Err(DbError::Unsupported);
                }
                Ok((Some(row.revision), stored.receipt))
            })
            .await?;
        slot.saved = saved;
        slot.revision = revision;
        Ok(slot)
    }

    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Database<'_>) -> Result<T, DbError> + Send + 'static,
    ) -> Result<T, DownloadError> {
        let (profile, session) = (self.client.profile_id(), self.client.session_id());
        let guard = self.token.clone();
        let expires = self.expires;
        self.client
            .submit(move |db| {
                if profile == 0
                    || db.profile_id() != profile
                    || db.session_id() != session
                    || guard.is_cancelled()
                    || Instant::now() >= expires
                {
                    return Err(DbError::Stale);
                }
                work(db)
            })
            .map_err(|_| UNAVAILABLE)?
            .recv()
            .await
            .map_err(|_| UNAVAILABLE)?
            .map_err(|_| UNAVAILABLE)
    }

    pub fn guard(&self, profile: u64) -> Result<CancelToken, DownloadError> {
        if self.client.profile_id() != profile
            || self.token.is_cancelled()
            || Instant::now() >= self.expires
        {
            return Err(UNAVAILABLE);
        }
        Ok(self.token.clone())
    }

    /// A loaded row is a snapshot, never permission to act in a later
    /// profile session. A missing row must still be missing for a new save.
    pub async fn check(&self) -> Result<(), DownloadError> {
        let key = self.key.clone();
        let expected = self.revision;
        self.run(move |db| {
            if db.get(Collection::Queue, &key)?.map(|row| row.revision) != expected {
                return Err(DbError::Stale);
            }
            Ok(())
        })
        .await
    }

    pub fn saved(&self) -> Option<&FileCheckpoint> {
        self.saved.as_ref()
    }

    /// A claim retires the old receipt before the next GET. An abandoned
    /// probe leaves it untouched. Two windows cannot take the same revision.
    pub async fn replace(&mut self, receipt: Option<FileCheckpoint>) -> Result<(), DownloadError> {
        let owner = self.token.clone();
        Self::replace_checked([self], [receipt], [owner]).await
    }

    /// One existing receipt per destination, even for a joint decision.
    /// The same writer must accept every reviewed revision or none of them.
    pub async fn replace_checked<const N: usize>(
        slots: [&mut Self; N],
        receipts: [Option<FileCheckpoint>; N],
        owners: [CancelToken; N],
    ) -> Result<(), DownloadError> {
        let first = slots.first().ok_or(UNAVAILABLE)?;
        let profile = first.client.profile_id();
        let session = first.client.session_id();
        let mut records = Vec::with_capacity(N);
        let mut saved = Vec::with_capacity(N);
        for (slot, receipt) in slots.iter().zip(receipts) {
            if slot.client.session_id() != session || slot.saved.is_some() == receipt.is_some() {
                return Err(UNAVAILABLE);
            }
            let guard = slot.guard(profile)?;
            let stored = Stored {
                format: FORMAT,
                profile,
                receipt,
            };
            let value = serde_json::to_vec(&stored).map_err(|_| UNAVAILABLE)?;
            records.push((slot.key.clone(), slot.revision, value, guard, slot.expires));
            saved.push(stored.receipt);
        }
        let revision = first
            .run(move |db| {
                let changes = records
                    .iter()
                    .map(|(key, expected, value, ..)| Change {
                        collection: Collection::Queue,
                        key,
                        expected: *expected,
                        value,
                    })
                    .collect::<Vec<_>>();
                db.commit_checked(session, &changes, || {
                    let now = Instant::now();
                    if owners.iter().any(CancelToken::is_cancelled)
                        || records
                            .iter()
                            .any(|(.., guard, expires)| guard.is_cancelled() || now >= *expires)
                    {
                        return Err(DbError::Stale);
                    }
                    Ok(())
                })
            })
            .await?;
        for (slot, receipt) in slots.into_iter().zip(saved) {
            slot.revision = Some(revision);
            slot.saved = receipt;
        }
        Ok(())
    }
}
