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

/// Opaque companion record keyed by file identity (zero plaintext). Detects
/// viewer swap/uninstall or source file revision change while keeping every
/// saved `viewer-passage/v1/` bookmark intact. Cleared atomically when the
/// owning viewer's bookmark is explicitly forgotten.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileRecord {
    file: [u8; 32],
    #[serde(deserialize_with = "Option::deserialize")]
    package: Option<[u8; 32]>,
    #[serde(deserialize_with = "Option::deserialize")]
    revision: Option<[u8; 32]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui::plugins::viewers) enum StorageMismatch {
    ViewerChanged,
    SourceRevised,
}

#[derive(Clone, Copy)]
pub(in crate::ui::plugins::viewers) struct Slot {
    profile: Profile,
    original: [u8; 32],
    file_meta: Option<([u8; 32], [u8; 32], [u8; 32])>,
    revision: Option<u64>,
    file_revision: Option<u64>,
    pub(super) mark: Option<Place>,
    pub(super) mismatch: Option<StorageMismatch>,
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
            file_meta: None,
            revision: None,
            file_revision: None,
            mark: None,
            mismatch: None,
        }
    }

    pub(in crate::ui::plugins::viewers) fn with_file_meta(
        mut self,
        file: [u8; 32],
        package: [u8; 32],
        revision: [u8; 32],
    ) -> Self {
        self.file_meta = Some((file, package, revision));
        self
    }

    fn key(&self) -> String {
        format!("viewer-passage/v1/{}", hex_encode(&self.original))
    }

    fn file_key(file: &[u8; 32]) -> String {
        format!("viewer-file/v1/{}", hex_encode(file))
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
                self.mismatch = None;
                self.file_revision = None;
                if let Some((file, package, revision)) = self.file_meta {
                    let fkey = Self::file_key(&file);
                    if let Some(frow) = db.get(Collection::Progress, &fkey)? {
                        let meta: FileRecord = bounded_json::decode_exact(&frow.value, LIMIT)
                            .map_err(|_| DbError::Corrupt)?;
                        if meta.file != file {
                            return Err(DbError::Corrupt);
                        }
                        self.file_revision = Some(frow.revision);
                        if self.mark.is_none() && meta.package.is_some_and(|p| p != package) {
                            self.mismatch = Some(StorageMismatch::ViewerChanged);
                        } else if self.mark.is_some()
                            && meta.package == Some(package)
                            && meta.revision.is_some_and(|r| r != revision)
                        {
                            self.mismatch = Some(StorageMismatch::SourceRevised);
                        }
                    }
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
                let mut fkey_buf = None;
                let mut fbytes_buf = None;
                if let Some((file, package, revision)) = self.file_meta {
                    let fkey = Self::file_key(&file);
                    let existing = db.get(Collection::Progress, &fkey)?;
                    if mark.is_some() {
                        self.file_revision = existing.map(|r| r.revision);
                        let fbytes = bounded_json::encode(
                            &FileRecord {
                                file,
                                package: Some(package),
                                revision: Some(revision),
                            },
                            LIMIT,
                        )
                        .map_err(|_| DbError::Limit)?;
                        fkey_buf = Some(fkey);
                        fbytes_buf = Some(fbytes);
                    } else if let Some(frow) = existing {
                        let meta: FileRecord = bounded_json::decode_exact(&frow.value, LIMIT)
                            .map_err(|_| DbError::Corrupt)?;
                        if meta.file != file {
                            return Err(DbError::Corrupt);
                        }
                        if meta.package == Some(package) {
                            self.file_revision = Some(frow.revision);
                            let fbytes = bounded_json::encode(
                                &FileRecord {
                                    file,
                                    package: None,
                                    revision: None,
                                },
                                LIMIT,
                            )
                            .map_err(|_| DbError::Limit)?;
                            fkey_buf = Some(fkey);
                            fbytes_buf = Some(fbytes);
                        }
                    }
                }
                let mut changes = vec![Change {
                    collection: Collection::Progress,
                    key: &key,
                    expected: self.revision,
                    value: &bytes,
                }];
                if let (Some(fkey), Some(fbytes)) = (fkey_buf.as_deref(), fbytes_buf.as_deref()) {
                    changes.push(Change {
                        collection: Collection::Progress,
                        key: fkey,
                        expected: self.file_revision,
                        value: fbytes,
                    });
                }
                let rev = db.commit_checked(self.profile.1, &changes, live)?;
                self.revision = Some(rev);
                if fkey_buf.is_some() {
                    self.file_revision = Some(rev);
                }
                self.mark = mark;
                self.mismatch = None;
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
