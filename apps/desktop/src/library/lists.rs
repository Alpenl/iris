//! A named list lives in the profile's existing Queue collection. The
//! desktop only holds a rendered snapshot and short-lived local grants.
use super::{MediaKey, ProfileClient};
use iris_app::playlist::{ListVersion, PlaylistCheckpoint, RowId, Selection, Track};
use iris_base::rt::CancelToken;
use iris_data::{
    db::{Database, DbError},
    library::LibraryIndex,
    playlist::{PlaylistStore, PlaylistSummary},
};

#[cfg(test)]
mod tests;

pub(crate) enum Job {
    Catalog,
    Create(String, Track),
    Open(ListVersion),
    Append(ListVersion, Track),
    Move(Selection, Option<RowId>),
    Save(PlaylistCheckpoint, u64),
}

pub(crate) enum Page {
    Catalog(Vec<PlaylistSummary>),
    List(PlaylistStore),
}

fn check_media(db: &Database<'_>, media: MediaKey) -> Result<(), DbError> {
    let index = LibraryIndex::open(db).map_err(|_| DbError::Stale)?;
    if !index.view().get(media).is_some_and(|item| item.available) {
        return Err(DbError::Stale);
    }
    Ok(())
}

fn open(db: &Database<'_>, version: ListVersion) -> Result<PlaylistStore, DbError> {
    PlaylistStore::open(db, version.id)?
        .filter(|store| store.list().version() == version)
        .ok_or(DbError::Conflict)
}

fn execute(db: &mut Database<'_>, job: Job, stop: &CancelToken) -> Result<Page, DbError> {
    let current = || {
        if stop.is_cancelled() {
            Err(DbError::Stale)
        } else {
            Ok(())
        }
    };
    current()?;
    let list = match job {
        Job::Catalog => return PlaylistStore::catalog(db).map(Page::Catalog),
        Job::Open(version) => open(db, version)?,
        Job::Create(name, track) => {
            check_media(db, track.media)?;
            current()?;
            PlaylistStore::create(db, name, vec![track])?
        }
        Job::Append(version, track) => {
            let mut store = open(db, version)?;
            check_media(db, track.media)?;
            current()?;
            store.edit(db, |list| list.insert_before(version, None, vec![track]))?;
            store
        }
        Job::Move(selected, before) => {
            let mut store = open(db, selected.version)?;
            current()?;
            store.edit(db, |list| list.move_before(selected, before))?;
            store
        }
        Job::Save(checkpoint, revision) => {
            let mut store = open(db, checkpoint.selected.version)?;
            // A checkpoint can change without bumping the logical list version.
            if revision != store.revision() {
                return Err(DbError::Conflict);
            }
            current()?;
            store.save_checkpoint(db, Some(checkpoint))?;
            store
        }
    };
    Ok(Page::List(list))
}

/// Hash the exact granted file off the profile writer. A changed file must
/// not lend its former identity to a new list or an explicit insertion.
pub(crate) async fn run(
    client: ProfileClient,
    job: Job,
    source: Option<(MediaKey, std::path::PathBuf)>,
    cancel: CancelToken,
) -> Result<Page, DbError> {
    // Creating or appending requires a grant for this exact row.
    if let Job::Create(_, track) | Job::Append(_, track) = &job
        && source
            .as_ref()
            .is_none_or(|(media, _)| *media != track.media)
    {
        return Err(DbError::Stale);
    }
    if let Some((media, path)) = source
        && super::resolve(&client, path, cancel.clone())
            .await
            .map_err(|_| DbError::Stale)?
            != Some(media)
    {
        return Err(DbError::Stale);
    }
    client
        .submit(move |db| execute(db, job, &cancel))
        .map_err(|_| DbError::Busy)?
        .recv()
        .await
        .map_err(|_| DbError::Busy)?
}
