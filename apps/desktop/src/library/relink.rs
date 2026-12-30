//! Only the native picker grants a candidate. Stored paths are labels,
//! grouping metadata and (on explicit folder choice) a single basename.
use super::{MediaKey, ProfileClient, startup};
use iris_app::feed::{Location, Mark};
use iris_base::rt::CancelToken;
use iris_data::{
    db::{Database, DbError},
    library::{AuthorizedFile, IndexError, LibraryIndex, LibraryRevision, Relink},
};
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Owner {
    profile: u64,
    session: u64,
}

impl Owner {
    pub(crate) fn ordinary(mode: startup::Mode, client: &ProfileClient) -> Option<Self> {
        (mode == startup::Mode::Normal).then_some(Self {
            profile: client.profile_id(),
            session: client.session_id(),
        })
    }

    fn check(self, db: &Database<'_>, stop: &CancelToken) -> Result<()> {
        if stop.is_cancelled() || self.profile != db.profile_id() || self.session != db.session_id()
        {
            Err(Error::Changed)
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub key: MediaKey,
    base: LibraryRevision,
}

pub(crate) struct Record {
    pub target: Target,
    pub path: PathBuf,
    pub favorite: bool,
    pub bookmarked: bool,
    pub available: bool,
}

pub(crate) enum Candidate {
    Folder(PathBuf),
    File(PathBuf),
}

pub(crate) enum Work {
    Refresh,
    Favorite(Target, bool),
    Bookmark(Target, bool),
    Disconnect(Target),
    Preview(Target, Candidate),
    Confirm(Box<Relink>),
}

pub(crate) enum Response {
    Rows(Vec<Record>),
    Review(Box<Relink>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Error {
    Busy,
    Changed,
    Candidate,
}

type Result<T> = std::result::Result<T, Error>;

impl From<IndexError> for Error {
    fn from(e: IndexError) -> Self {
        match e {
            IndexError::Database(DbError::Stale | DbError::Conflict) => Self::Changed,
            IndexError::Database(_) => Self::Busy,
            _ => Self::Changed,
        }
    }
}

fn local(index: &LibraryIndex, target: Target) -> Result<&Path> {
    if target.base != index.revision() {
        return Err(Error::Changed);
    }
    let entry = index.view().get(target.key).ok_or(Error::Changed)?;
    match &entry.location {
        Location::Local(file) => Ok(&file.path),
        Location::Remote { .. } => Err(Error::Changed),
    }
}

fn rows(index: LibraryIndex, stop: &CancelToken) -> Result<Response> {
    let base = index.revision();
    let mut items = Vec::new();
    for entry in index.view().entries() {
        if stop.is_cancelled() {
            return Err(Error::Changed);
        }
        if let Location::Local(file) = &entry.location {
            items.push(Record {
                target: Target {
                    key: entry.key,
                    base,
                },
                path: file.path.clone(),
                available: entry.available,
                favorite: entry.favorite,
                bookmarked: entry.bookmarked,
            });
        }
    }
    Ok(Response::Rows(items))
}

fn preview(
    index: &LibraryIndex,
    target: Target,
    candidate: Candidate,
    stop: &CancelToken,
) -> Result<Response> {
    let old = local(index, target)?;
    if stop.is_cancelled() || index.view().get(target.key).is_none_or(|row| row.available) {
        return Err(Error::Changed);
    }
    let (selected, folder) = match candidate {
        Candidate::Folder(path) => (path, true),
        Candidate::File(path) => (path, false),
    };
    if !selected.is_absolute()
        || selected
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(Error::Candidate);
    }
    let selected = startup::resolve_local(&selected).ok_or(Error::Candidate)?;
    let path = if folder {
        if !selected.is_dir() {
            return Err(Error::Candidate);
        }
        selected.join(old.file_name().ok_or(Error::Changed)?)
    } else {
        selected
    };
    if stop.is_cancelled() || !startup::recheck_media(&path) {
        return Err(Error::Candidate);
    }
    let picked = index
        .preview_relink_cancellable(
            target.key,
            AuthorizedFile {
                path,
                captured: None,
            },
            stop,
        )
        .map_err(|_| Error::Candidate)?;
    Ok(Response::Review(Box::new(picked)))
}

pub(crate) async fn run(
    client: ProfileClient,
    owner: Owner,
    job: Work,
    stop: CancelToken,
) -> Result<Response> {
    if stop.is_cancelled()
        || owner.profile != client.profile_id()
        || owner.session != client.session_id()
    {
        return Err(Error::Changed);
    }
    let edit = match job {
        Work::Preview(target, selection) => {
            let index = super::snapshot(&client, &stop)
                .await
                .map_err(|_| Error::Busy)?;
            return preview(&index, target, selection, &stop);
        }
        Work::Confirm(choice) => {
            // Hash before occupying the serialized writer. The stamp, key,
            // grant and catalog revision are checked again at publication.
            if !choice.belongs_to(owner.profile, owner.session) {
                return Err(Error::Changed);
            }
            let verified = choice.recheck(&stop)?;
            Edit::Relink(verified)
        }
        Work::Disconnect(target) => Edit::Disconnect(target),
        Work::Favorite(target, desired) => Edit::Favorite(target, desired),
        Work::Bookmark(target, desired) => Edit::Bookmark(target, desired),
        Work::Refresh => Edit::Refresh,
    };
    let check = stop.clone();
    let index = client
        .submit(move |db| apply(db, owner, edit, &check))
        .map_err(|_| Error::Busy)?
        .recv()
        .await
        .map_err(|_| Error::Busy)??;
    rows(index, &stop)
}

enum Edit {
    Refresh,
    Favorite(Target, bool),
    Bookmark(Target, bool),
    Disconnect(Target),
    Relink(iris_data::library::VerifiedRelink),
}

fn apply(
    db: &mut Database<'_>,
    owner: Owner,
    edit: Edit,
    stop: &CancelToken,
) -> Result<LibraryIndex> {
    owner.check(db, stop)?;
    let mut index = LibraryIndex::open(db)?;
    match edit {
        Edit::Refresh => return Ok(index),
        Edit::Favorite(target, desired) => {
            local(&index, target)?;
            index.mark_cancellable(db, target.base, target.key, Mark::Favorite(desired), stop)?;
        }
        Edit::Bookmark(target, desired) => {
            local(&index, target)?;
            index.mark_cancellable(db, target.base, target.key, Mark::Bookmarked(desired), stop)?;
        }
        Edit::Disconnect(target) => {
            let dir = local(&index, target)?
                .parent()
                .ok_or(Error::Changed)?
                .to_owned();
            if index
                .view()
                .get(target.key)
                .is_none_or(|row| !row.available)
            {
                return Err(Error::Changed);
            }
            index.disconnect_cancellable(db, target.base, &dir, stop)?;
        }
        Edit::Relink(verified) => index.confirm_verified_relink(db, verified, stop)?,
    }
    // Return the persisted observation used by the next writer, not this
    // transaction's transient in-memory scan generation.
    Ok(LibraryIndex::open(db)?)
}
