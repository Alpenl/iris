//! One undo history for one decoded load. Never reuse a history for another
//! photo, even if a gallery row or filename happens to match.
use super::{CancelToken, DbError, Edit, Photo, Target};
use crate::profile::ProfileClient;
use iris_data::{
    ProfileMode,
    annotations::{MarkHistory, MarkSnapshot},
    db::Database,
    library::LibraryIndex,
};
use iris_plugin_host::{culling::Mark, highlights::Location};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub(super) struct Book {
    target: Target,
    photo: Photo,
    history: Arc<Mutex<MarkHistory>>,
}

type Result<T> = std::result::Result<T, DbError>;

impl Book {
    pub fn new(target: Target, photo: Photo) -> Self {
        Self {
            target,
            photo,
            history: Arc::default(),
        }
    }

    pub fn matches(&self, target: Target, photo: &Photo) -> bool {
        self.target == target && &self.photo == photo
    }

    fn check(&self, db: &Database<'_>, stop: &CancelToken) -> Result<()> {
        if self.target.mode != ProfileMode::Normal
            || self.target.session != db.session_id()
            || self.target.media.profile.0 != db.profile_id()
            || stop.is_cancelled()
        {
            return Err(DbError::Stale);
        }
        Ok(())
    }

    /// Hash only the already decoded file, off the profile writer. Confirm
    /// the resulting proof on that writer immediately before publication.
    pub async fn run(
        self,
        profile: ProfileClient,
        stop: CancelToken,
        seen: Option<MarkSnapshot>,
        edit: Edit,
    ) -> Result<MarkSnapshot> {
        let key = self.target.media;
        if seen.is_some_and(|snapshot| snapshot.media() != key) || stop.is_cancelled() {
            return Err(DbError::Stale);
        }
        let read = self.clone();
        let token = stop.clone();
        let (index, before) = profile
            .submit(move |db| -> Result<_> {
                read.check(db, &token)?;
                let index = LibraryIndex::open(db).map_err(|_| DbError::Storage)?;
                Ok((index, db.photo_marks(key)?))
            })
            .map_err(|_| DbError::Busy)?
            .recv()
            .await
            .map_err(|_| DbError::Storage)??;
        let entry = index
            .view()
            .get(key)
            .filter(|row| row.available)
            .ok_or(DbError::Stale)?;
        let Location::Local(file) = &entry.location else {
            return Err(DbError::Stale);
        };
        if !self.photo.matches_path(&file.path) {
            return Err(DbError::Stale);
        }
        self.photo.verify(&stop).map_err(|_| DbError::Stale)?;
        let verified = index
            .resolve_local(&file.path, &stop)
            .map_err(|_| DbError::Stale)?
            .ok_or(DbError::Stale)?;
        self.photo.verify(&stop).map_err(|_| DbError::Stale)?;
        let seen = seen.unwrap_or(before);
        profile
            .submit(move |db| {
                self.check(db, &stop)?;
                if verified.confirm(db).map_err(|_| DbError::Stale)? != key {
                    return Err(DbError::Stale);
                }
                let mut history = self.history.lock().map_err(|_| DbError::Storage)?;
                self.check(db, &stop)?;
                match edit {
                    Edit::Read => db.photo_marks(key),
                    Edit::Rate(stars) => history.set(db, seen, Mark::Rating(stars)),
                    Edit::Color(label) => history.set(db, seen, Mark::Color(label)),
                    Edit::Reject => history.set(db, seen, Mark::Rejected(!seen.value().rejected())),
                    Edit::Undo => history.undo(db),
                    Edit::Redo => history.redo(db),
                }
            })
            .map_err(|_| DbError::Busy)?
            .recv()
            .await
            .map_err(|_| DbError::Storage)?
    }
}
