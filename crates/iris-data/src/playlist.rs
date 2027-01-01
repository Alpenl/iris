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

fn key(id: PlaylistId) -> String {
    format!("{PREFIX}{:020}", id.0)
}

fn safe_labels(list: &Playlist) -> bool {
    !has_control_or_bidi(list.name())
        && !list
            .rows()
            .iter()
            .any(|row| row.track.title.as_deref().is_some_and(has_control_or_bidi))
}

fn domain(error: PlaylistError) -> DbError {
    match error {
        PlaylistError::Limit => DbError::Limit,
        PlaylistError::Stale => DbError::Stale,
        _ => DbError::Invalid,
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

const ORDERS: [(Order, PlaybackMode); 4] = [
    (Order::Pause, PlaybackMode::Pause),
    (Order::Next, PlaybackMode::Next),
    (Order::RepeatAll, PlaybackMode::RepeatAll),
    (Order::Shuffle, PlaybackMode::Shuffle),
];

impl Document {
    fn snapshot(list: &Playlist, checkpoint: Option<PlaylistCheckpoint>) -> Result<Self, DbError> {
        if !safe_labels(list) {
            return Err(DbError::Invalid);
        }
        let checkpoint = checkpoint
            .map(|state| {
                state.validate(list).map_err(domain)?;
                let order = ORDERS
                    .into_iter()
                    .find_map(|(o, m)| (m == state.order).then_some(o))
                    .ok_or(DbError::Invalid)?;
                Ok::<_, DbError>(Position {
                    row: state.selected.row.0,
                    order,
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

fn encode(version: ListVersion, document: Document) -> Result<Vec<u8>, DbError> {
    serde_json::to_vec(&Stored {
        format: FORMAT,
        profile: version.profile.0,
        id: version.id.0,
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
    let value = encode(version, document)?;
    db.commit(
        session,
        &[Change {
            collection: Collection::Queue,
            key: &key(version.id),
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
        let list = Self::new_list(db, name, tracks)?;
        let session = db.session_id();
        let snapshot = Document::snapshot(&list, None)?;
        let revision = commit(db, session, list.version(), None, snapshot)?;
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
        let version = list.version();
        Ok((
            key(version.id),
            encode(version, Document::snapshot(&list, None)?)?,
        ))
    }

    pub fn open(db: &Database<'_>, id: PlaylistId) -> Result<Option<Self>, DbError> {
        if id.0 == 0 {
            return Err(DbError::Invalid);
        }
        let name = key(id);
        let Some(record) = db.get(Collection::Queue, &name)? else {
            return Ok(None);
        };
        Self::decode(db, &name, record.revision, &record.value)
    }

    fn decode(
        db: &Database<'_>,
        name: &str,
        record_revision: u64,
        value: &[u8],
    ) -> Result<Option<Self>, DbError> {
        let stored: Stored = serde_json::from_slice(value).map_err(|_| DbError::Corrupt)?;
        if stored.format != FORMAT {
            return Err(DbError::Unsupported);
        }
        let id = PlaylistId(stored.id);
        let profile = ProfileId(stored.profile);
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
            .map(|r| PlaylistRow {
                id: RowId(r.row),
                track: Track {
                    media: MediaKey {
                        profile,
                        content: ContentId(r.content),
                        revision: ContentRevision(r.revision),
                    },
                    title: r.title,
                },
            })
            .collect();
        let list =
            Playlist::restore(version, name, last_row, rows).map_err(|_| DbError::Corrupt)?;
        if !safe_labels(&list) {
            return Err(DbError::Corrupt);
        }
        let checkpoint = checkpoint
            .map(|s| {
                let cp = PlaylistCheckpoint {
                    selected: Selection {
                        version,
                        row: RowId(s.row),
                    },
                    order: ORDERS.into_iter().find(|(o, _)| *o == s.order).unwrap().1,
                    looping: s.looping,
                };
                cp.validate(&list).map_err(|_| DbError::Corrupt)?;
                Ok::<_, DbError>(cp)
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

    pub fn list(&self) -> &Playlist {
        &self.list
    }
    pub fn checkpoint(&self) -> Option<PlaylistCheckpoint> {
        self.checkpoint
    }

    /// SQLite revision also advances on checkpoint changes. This is distinct
    /// from the logical list version used for edits and row selection.
    pub fn revision(&self) -> u64 {
        self.revision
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
        let version = self.list.version();
        if db.session_id() != self.session || db.profile_id() != version.profile.0 {
            return Err(DbError::Stale);
        }
        if db
            .get(Collection::Queue, &key(version.id))?
            .map(|record| record.revision)
            != Some(self.revision)
        {
            return Err(DbError::Conflict);
        }
        Ok(())
    }

    pub fn save_checkpoint(
        &mut self,
        db: &mut Database<'_>,
        checkpoint: Option<PlaylistCheckpoint>,
    ) -> Result<(), DbError> {
        if checkpoint == self.checkpoint {
            return self.check_current(db);
        }
        let snapshot = Document::snapshot(&self.list, checkpoint)?;
        self.revision = commit(
            db,
            self.session,
            self.list.version(),
            Some(self.revision),
            snapshot,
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
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
