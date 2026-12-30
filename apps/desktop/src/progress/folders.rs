//! A folder preference is independent of library membership. Only the
//! already granted, canonical file supplies its parent. Never scan siblings.
use super::profile_error;
use crate::profile::{Pending, ProfileClient};
use iris_app::{
    OpenIntent, OpenRequest, file_intent,
    resume::{FolderSkip, local_parent},
};
use iris_data::library::folders::{self, directory_id};
use iris_data::{
    ProfileMode,
    db::{Change, Collection, Database, DbError},
};
use std::path::Path;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Folder {
    profile: u64,
    session: u64,
    digest: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub(crate) folder: Folder,
    pub(crate) revision: Option<u64>,
    pub(crate) rule: FolderSkip,
}

impl Folder {
    pub(crate) fn capture(
        client: &ProfileClient,
        mode: ProfileMode,
        request: &OpenRequest,
    ) -> Option<Self> {
        if mode != ProfileMode::Normal || file_intent(request.path()) != OpenIntent::Media {
            return None;
        }
        let parent = local_parent(request)?;
        let profile = client.profile_id();
        Some(Self {
            profile,
            session: client.session_id(),
            digest: directory_id(profile, parent),
        })
    }

    pub(crate) fn owns(self, client: &ProfileClient) -> bool {
        self.profile == client.profile_id() && self.session == client.session_id()
    }

    fn key(self) -> String {
        folders::key(&self.digest)
    }

    // Strict schema, also binding the payload to its key. Two zeros are a
    // cleared rule. Keep its revision so a stale edit cannot recreate it.
    fn encode(self, rule: FolderSkip) -> Vec<u8> {
        folders::encode(&self.digest, rule)
    }

    fn get(self, db: &Database<'_>) -> Result<Snapshot, DbError> {
        if self.session != db.session_id() || self.profile != db.profile_id() {
            return Err(DbError::Stale);
        }
        let record = db.get(Collection::Progress, &self.key())?;
        let (revision, rule) = if let Some(row) = record {
            (
                Some(row.revision),
                folders::decode(&self.digest, &row.value).ok_or(DbError::Corrupt)?,
            )
        } else {
            (None, FolderSkip::default())
        };
        Ok(Snapshot {
            folder: self,
            revision,
            rule,
        })
    }

    pub(crate) async fn read(self, client: &ProfileClient) -> Result<Snapshot, DbError> {
        if !self.owns(client) {
            return Err(DbError::Stale);
        }
        client
            .submit(move |db| self.get(db))
            .map_err(profile_error)?
            .recv()
            .await
            .map_err(profile_error)?
    }
}

impl Snapshot {
    pub(crate) fn lookup(self, parent: &Path) -> Option<FolderSkip> {
        (self.folder.digest == directory_id(self.folder.profile, parent)).then_some(self.rule)
    }

    pub(crate) fn write(
        self,
        client: &ProfileClient,
        rule: FolderSkip,
    ) -> Result<Pending<Result<Self, DbError>>, DbError> {
        if !self.folder.owns(client) {
            return Err(DbError::Stale);
        }
        if self.rule == rule {
            return Err(DbError::Invalid);
        }
        client
            .submit(move |db| {
                if self.folder.get(db)? != self {
                    return Err(DbError::Conflict);
                }
                let revision = db.commit(
                    self.folder.session,
                    &[Change {
                        collection: Collection::Progress,
                        key: &self.folder.key(),
                        expected: self.revision,
                        value: &self.folder.encode(rule),
                    }],
                )?;
                Ok(Self {
                    revision: Some(revision),
                    rule,
                    ..self
                })
            })
            .map_err(profile_error)
    }
}
