//! Each list is one versioned SQLite record. Row order, high-water mark and
//! the last confirmed selection publish together. Browsing, insertions and
//! access capabilities are never persisted.
use crate::db::{Change, Collection, Database, DbError};
use iris_base::text::has_control_or_bidi;
use iris_core::{
    library::{ContentId, ContentRevision, MediaKey, ProfileId},
    playlist::{
        ListVersion, PlaybackMode, Playlist, PlaylistCheckpoint, PlaylistError, PlaylistId,
        PlaylistRow, RowId, Selection, Track,
    },
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const PREFIX: &str = "playlist/";
const FORMAT: u8 = 1;

crate::getters! {
    fn key(id: PlaylistId) -> String { format!("{PREFIX}{:020}", id.0) }
    fn safe_labels(list: &Playlist) -> bool {
        !has_control_or_bidi(list.name())
            && !list.rows().iter().any(|r| r.track.title.as_deref().is_some_and(has_control_or_bidi))
    }
    fn domain(error: PlaylistError) -> DbError {
        match error {
            PlaylistError::Limit => DbError::Limit,
            PlaylistError::Stale => DbError::Stale,
            _ => DbError::Invalid,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    format: u8,
    profile: u64,
    id: u64,
    document: Document,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Document {
    List {
        name: String,
        revision: u64,
        last_row: u64,
        rows: Vec<StoredRow>,
        checkpoint: Option<Position>,
    },
    Deleted,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRow {
    row: u64,
    content: u64,
    revision: u64,
    title: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Position {
    row: u64,
    order: Order,
    looping: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Order {
    Pause,
    Next,
    RepeatAll,
    Shuffle,
}

impl Order {
    fn from_mode(mode: PlaybackMode) -> Option<Self> {
        Some(match mode {
            PlaybackMode::Pause => Self::Pause,
            PlaybackMode::Next => Self::Next,
            PlaybackMode::RepeatAll => Self::RepeatAll,
            PlaybackMode::Shuffle => Self::Shuffle,
            _ => return None,
        })
    }

    fn mode(self) -> PlaybackMode {
        match self {
            Self::Pause => PlaybackMode::Pause,
            Self::Next => PlaybackMode::Next,
            Self::RepeatAll => PlaybackMode::RepeatAll,
            Self::Shuffle => PlaybackMode::Shuffle,
        }
    }
}

impl Document {
    fn snapshot(list: &Playlist, checkpoint: Option<PlaylistCheckpoint>) -> Result<Self, DbError> {
        if !safe_labels(list) {
            return Err(DbError::Invalid);
        }
        let checkpoint = checkpoint
            .map(|state| {
                state.validate(list).map_err(domain)?;
                Ok::<_, DbError>(Position {
                    row: state.selected.row.0,
                    order: Order::from_mode(state.order).ok_or(DbError::Invalid)?,
                    looping: state.looping,
                })
            })
            .transpose()?;
        Ok(Self::List {
            name: list.name().to_owned(),
            revision: list.version().revision,
            last_row: list.last_row(),
            rows: list
                .rows()
                .iter()
                .map(|item| StoredRow {
                    row: item.id.0,
                    content: item.track.media.content.0,
                    revision: item.track.media.revision.0,
                    title: item.track.title.clone(),
                })
                .collect(),
            checkpoint,
        })
    }
}

fn encode(v: ListVersion, document: Document) -> Result<Vec<u8>, DbError> {
    serde_json::to_vec(&Stored {
        format: FORMAT,
        profile: v.profile.0,
        id: v.id.0,
        document,
    })
    .map_err(|_| DbError::Invalid)
}

fn commit(
    db: &mut Database<'_>,
    session: u64,
    version: ListVersion,
    expected: Option<u64>,
    document: Document,
) -> Result<u64, DbError> {
    if session != db.session_id() || version.profile.0 != db.profile_id() {
        return Err(DbError::Stale);
    }
    let (k, value) = (key(version.id), encode(version, document)?);
    db.commit(
        session,
        &[Change {
            collection: Collection::Queue,
            key: &k,
            expected,
            value: &value,
        }],
    )
}

pub struct PlaylistSummary {
    pub version: ListVersion,
    pub name: String,
    pub rows: usize,
}

pub struct PlaylistStore {
    session: u64,
    revision: u64,
    list: Playlist,
    checkpoint: Option<PlaylistCheckpoint>,
}

impl PlaylistStore {
    /// The profile writer serializes commits. Its next revision supplies an
    /// unused list identity; an occupied key still fails the absence check.
    pub fn create(
        db: &mut Database<'_>,
        name: String,
        tracks: Vec<Track>,
    ) -> Result<Self, DbError> {
        let (list, session) = (Self::new_list(db, name, tracks)?, db.session_id());
        let revision = commit(
            db,
            session,
            list.version(),
            None,
            Document::snapshot(&list, None)?,
        )?;
        Ok(Self {
            session,
            revision,
            list,
            checkpoint: None,
        })
    }

    fn new_list(db: &Database<'_>, name: String, tracks: Vec<Track>) -> Result<Playlist, DbError> {
        let id = PlaylistId(db.revision()?.checked_add(1).ok_or(DbError::Limit)?);
        let mut list = Playlist::new(ProfileId(db.profile_id()), id, name).map_err(domain)?;
        list.insert_before(list.version(), None, tracks)
            .map_err(domain)?;
        Ok(list)
    }

    /// Use exactly the ordinary representation, with an absence precondition.
    pub(crate) fn prepare_create(
        db: &Database<'_>,
        name: String,
        tracks: Vec<Track>,
    ) -> Result<(String, Vec<u8>), DbError> {
        let list = Self::new_list(db, name, tracks)?;
        let v = list.version();
        Ok((key(v.id), encode(v, Document::snapshot(&list, None)?)?))
    }

    pub fn open(db: &Database<'_>, id: PlaylistId) -> Result<Option<Self>, DbError> {
        (id.0 != 0).then_some(()).ok_or(DbError::Invalid)?;
        let name = key(id);
        match db.get(Collection::Queue, &name)? {
            Some(r) => Self::decode(db, &name, r.revision, &r.value),
            None => Ok(None),
        }
    }

    fn decode(
        db: &Database<'_>,
        name: &str,
        record_revision: u64,
        value: &[u8],
    ) -> Result<Option<Self>, DbError> {
        let stored: Stored = serde_json::from_slice(value).map_err(|_| DbError::Corrupt)?;
        (stored.format == FORMAT)
            .then_some(())
            .ok_or(DbError::Unsupported)?;
        let (id, profile) = (PlaylistId(stored.id), ProfileId(stored.profile));
        if id.0 == 0 || id.0 > record_revision || profile.0 != db.profile_id() || key(id) != name {
            return Err(DbError::Corrupt);
        }
        let Document::List {
            name,
            revision,
            last_row,
            rows,
            checkpoint,
        } = stored.document
        else {
            return Ok(None);
        };
        let version = ListVersion {
            profile,
            id,
            revision,
        };
        let rows = rows
            .into_iter()
            .map(|r| {
                let media = MediaKey {
                    profile,
                    content: ContentId(r.content),
                    revision: ContentRevision(r.revision),
                };
                PlaylistRow {
                    id: RowId(r.row),
                    track: Track {
                        media,
                        title: r.title,
                    },
                }
            })
            .collect();
        let list =
            Playlist::restore(version, name, last_row, rows).map_err(|_| DbError::Corrupt)?;
        safe_labels(&list).then_some(()).ok_or(DbError::Corrupt)?;
        let checkpoint = checkpoint
            .map(|s| {
                let selected = Selection {
                    version,
                    row: RowId(s.row),
                };
                let cp = PlaylistCheckpoint {
                    selected,
                    order: s.order.mode(),
                    looping: s.looping,
                };
                cp.validate(&list)
                    .map_err(|_| DbError::Corrupt)
                    .map(|()| cp)
            })
            .transpose()?;
        Ok(Some(Self {
            session: db.session_id(),
            revision: record_revision,
            list,
            checkpoint,
        }))
    }

    pub fn catalog(db: &Database<'_>) -> Result<Vec<PlaylistSummary>, DbError> {
        let mut result = Vec::new();
        db.for_each_prefix(Collection::Queue, PREFIX, |name, revision, value| {
            if let Some(store) = Self::decode(db, name, revision, value)? {
                result.push(PlaylistSummary {
                    version: store.list.version(),
                    name: store.list.name().to_owned(),
                    rows: store.list.rows().len(),
                });
            }
            Ok(())
        })?;
        Ok(result)
    }

    crate::getters! {
        pub fn list(&self) -> &Playlist { &self.list }
        pub fn checkpoint(&self) -> Option<PlaylistCheckpoint> { self.checkpoint }
        /// SQLite revision also advances on checkpoint changes. This is distinct
        /// from the logical list version used for edits and row selection.
        pub fn revision(&self) -> u64 { self.revision }
    }

    pub fn edit(
        &mut self,
        db: &mut Database<'_>,
        edit: impl FnOnce(&mut Playlist) -> Result<(), PlaylistError>,
    ) -> Result<(), DbError> {
        let mut next = self.list.clone();
        edit(&mut next).map_err(domain)?;
        let version = next.version();
        let old = self.list.version();
        if version.profile != old.profile
            || version.id != old.id
            || next.last_row() < self.list.last_row()
            || version.revision <= old.revision
        {
            if next == self.list {
                return self.check_current(db);
            }
            return Err(DbError::Stale);
        }
        let prior: HashMap<_, _> = self
            .list
            .rows()
            .iter()
            .map(|row| (row.id, row.track.media))
            .collect();
        if next.rows().iter().any(|row| {
            row.id.0 <= self.list.last_row() && prior.get(&row.id) != Some(&row.track.media)
        }) {
            return Err(DbError::Stale);
        }
        let checkpoint = self.checkpoint.and_then(|mut state| {
            let previous = self.list.get(state.selected).ok()?;
            state.selected.version = version;
            let now = next.get(state.selected).ok()?;
            (now.media == previous.media).then_some(state)
        });
        let snapshot = Document::snapshot(&next, checkpoint)?;
        self.revision = commit(db, self.session, version, Some(self.revision), snapshot)?;
        self.list = next;
        self.checkpoint = checkpoint;
        Ok(())
    }

    fn check_current(&self, db: &Database<'_>) -> Result<(), DbError> {
        let v = self.list.version();
        if db.session_id() != self.session || db.profile_id() != v.profile.0 {
            return Err(DbError::Stale);
        }
        (db.get(Collection::Queue, &key(v.id))?.map(|r| r.revision) == Some(self.revision))
            .then_some(())
            .ok_or(DbError::Conflict)
    }

    pub fn save_checkpoint(
        &mut self,
        db: &mut Database<'_>,
        checkpoint: Option<PlaylistCheckpoint>,
    ) -> Result<(), DbError> {
        if checkpoint == self.checkpoint {
            return self.check_current(db);
        }
        let snap = Document::snapshot(&self.list, checkpoint)?;
        self.revision = commit(
            db,
            self.session,
            self.list.version(),
            Some(self.revision),
            snap,
        )?;
        self.checkpoint = checkpoint;
        Ok(())
    }

    /// Retire only the named document. Source media and the library survive.
    pub fn delete(self, db: &mut Database<'_>) -> Result<(), DbError> {
        commit(
            db,
            self.session,
            self.list.version(),
            Some(self.revision),
            Document::Deleted,
        )
        .map(drop)
    }
}

#[cfg(test)]
mod tests;
