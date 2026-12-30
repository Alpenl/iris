//! Select favorites or the frozen queue independently. Only an unambiguous
//! URI already indexed in this profile can be attached. An unavailable row
//! keeps its existing identity. Never open a path, URL or plugin from a row.
mod frozen;
mod metadata;

pub use frozen::UnmatchedReason;

use super::{
    ImportError::{self, Conflict, Expired, InvalidSource, SourceChanged, TargetChanged},
    Outcome, Status,
    source::{Snapshot, Version},
};
use crate::{
    db::{Change, Collection, Database, DbError},
    library::{IndexError, LibraryIndex},
    playlist::PlaylistStore,
    profile::next_session,
};
use iris_base::{bounded_json, fs_util::FileStamp, text::has_control_or_bidi};
use iris_core::{
    library::Location,
    playlist::{MAX_PLAYLIST_ROWS, PlaylistId, Track, valid_label},
};
use ring::digest::{self, Digest, SHA256};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

type Result<T> = std::result::Result<T, ImportError>;
const QUEUE_BYTES: usize = 8 << 20;
const LIST_NAME: &str = "Iris 0.0.67";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    Favorites,
    Queue,
    Annotations,
    FolderSkips,
}

impl Selection {
    fn read(self, source: &Path, db: &Database<'_>) -> Result<Snapshot> {
        let (name, lock, limit) = match self {
            Self::Favorites => ("records.tsv", "records.lock", 16 << 20),
            Self::Queue => ("queue.json", "queue.lock", QUEUE_BYTES),
            Self::Annotations => (
                "annotations.json",
                "annotations.lock",
                metadata::ANNOTATION_BYTES,
            ),
            Self::FolderSkips => (
                "folder-skips.json",
                "folder-skips.lock",
                metadata::FOLDER_BYTES,
            ),
        };
        Snapshot::read_file(source, db.profile().root()?, name, Some(lock), limit)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Queue {
    version: u32,
    order: String,
    items: Vec<Item>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Item {
    uri: String,
    title: String,
    kind: String,
}

struct SourceRow {
    row: usize,
    uri: String,
    title: Option<String>,
}

// a0453e73 store/queue.rs. Preserve each occurrence. Import the ordered
// document only, without inventing a selection or changing playback policy.
fn rows(selection: Selection, bytes: &[u8]) -> Result<Vec<SourceRow>> {
    if selection == Selection::Favorites {
        return Ok(frozen::favorites(bytes)
            .ok_or(InvalidSource)?
            .into_iter()
            .map(|(row, uri)| SourceRow {
                row,
                uri,
                title: None,
            })
            .collect());
    }
    // A struct deserializer alone also accepts positional arrays. Both the
    // document and every item must use the frozen writer's named fields.
    let queue: Queue = bounded_json::decode_exact(bytes, QUEUE_BYTES).map_err(|_| InvalidSource)?;
    if queue.version != 1
        || !matches!(
            queue.order.as_str(),
            "sequential" | "repeat_all" | "shuffle"
        )
        || queue.items.len() > MAX_PLAYLIST_ROWS
    {
        return Err(InvalidSource);
    }
    queue
        .items
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            if !matches!(row.kind.as_str(), "video" | "photo" | "audio")
                || row.uri.is_empty()
                || row.uri.len() > 8192
                || has_control_or_bidi(&row.uri)
                || has_control_or_bidi(&row.title)
                || (!row.title.is_empty() && !valid_label(&row.title))
            {
                return Err(InvalidSource);
            }
            Ok(SourceRow {
                row: index + 1,
                uri: row.uri,
                title: (!row.title.is_empty()).then_some(row.title),
            })
        })
        .collect()
}

/// One-based line, queue occurrence, or sorted object key in the selected document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unmatched {
    pub row: usize,
    pub reason: UnmatchedReason,
}

/// The report carries neither import authority nor private source strings.
#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    pub status: Status,
    pub source_bytes: u64,
    pub items: usize,
    pub unmatched: Vec<Unmatched>,
    pub offline: usize,
    pub duplicates: usize,
}

struct Write {
    collection: Collection,
    key: String,
    expected: Option<u64>,
    value: Vec<u8>,
}

struct Plan {
    summary: Report,
    writes: Vec<Write>,
}

fn plan(db: &Database<'_>, selection: Selection, bytes: &[u8]) -> Result<Plan> {
    let library = LibraryIndex::open(db).map_err(|error| match error {
        IndexError::Database(err) => ImportError::from(err),
        _ => ImportError::Database(DbError::Corrupt),
    })?;
    let (collection, marker) = match selection {
        Selection::Annotations => return metadata::annotations(db, &library, bytes),
        Selection::FolderSkips => return metadata::skips(db, &library, bytes),
        Selection::Favorites => (Collection::Library, "legacy/favorites"),
        Selection::Queue => (Collection::Queue, "legacy/queue"),
    };
    let rows = rows(selection, bytes)?;
    let wanted: HashSet<_> = rows.iter().map(|row| row.uri.as_str()).collect();
    let mut indexed = HashMap::new();
    for entry in library.view().entries() {
        if let Location::Local(file) = &entry.location
            && let Some(uri) = frozen::local_uri(&file.path)
            && wanted.contains(uri.as_str())
        {
            // Even a live path may have an older, disconnected occupant.
            indexed
                .entry(uri)
                .and_modify(|item| *item = None)
                .or_insert(Some(entry));
        }
    }
    let mut summary = Report {
        status: Status::Conflict,
        source_bytes: bytes.len() as u64,
        items: rows.len(),
        duplicates: rows.len() - wanted.len(),
        unmatched: Vec::new(),
        offline: 0,
    };
    drop(wanted);
    let mut tracks = Vec::new();
    let mut all_favorites = true;
    let mut binding = digest::Context::new(&SHA256);
    for SourceRow { row, uri, title } in rows {
        let entry = match indexed.get(&uri) {
            Some(Some(entry)) => entry,
            other => {
                let reason = if other.is_some() {
                    UnmatchedReason::Ambiguous
                } else {
                    frozen::absent(&uri)
                };
                summary.unmatched.push(Unmatched { row, reason });
                continue;
            }
        };
        summary.offline += usize::from(!entry.available);
        all_favorites &= entry.favorite;
        let media = entry.key;
        binding.update(&media.content.0.to_be_bytes());
        binding.update(&media.revision.0.to_be_bytes());
        tracks.push(Track { media, title });
    }
    let mut plan = Plan {
        summary,
        writes: Vec::new(),
    };
    if !plan.summary.unmatched.is_empty() {
        return Ok(plan);
    }
    let previous = db.get(collection, marker)?;
    let binding = binding.finish();
    if let Some(record) = previous {
        // Never resurrect a deleted list or reapply a favorite the user
        // explicitly cleared. The original commit revision is the list ID.
        let unchanged = record.value == binding.as_ref()
            && if selection == Selection::Favorites {
                all_favorites
            } else {
                PlaylistStore::open(db, PlaylistId(record.revision))?.is_some_and(|store| {
                    store.list().name() == LIST_NAME
                        && store
                            .list()
                            .rows()
                            .iter()
                            .map(|row| &row.track)
                            .eq(tracks.iter())
                })
            };
        if unchanged {
            plan.summary.status = Status::AlreadyMatches;
        }
        return Ok(plan);
    }
    if tracks.is_empty() || (selection == Selection::Favorites && all_favorites) {
        plan.summary.status = Status::AlreadyMatches;
        return Ok(plan);
    }
    if selection == Selection::Favorites {
        for (key, row) in library.favorite_changes(db, tracks.iter().map(|track| track.media))? {
            plan.writes.push(Write {
                collection,
                key,
                expected: Some(row.revision),
                value: row.value,
            });
        }
    } else {
        if PlaylistStore::catalog(db)?
            .iter()
            .any(|list| list.name.eq_ignore_ascii_case(LIST_NAME))
        {
            return Ok(plan);
        }
        let (key, value) = PlaylistStore::prepare_create(db, LIST_NAME.into(), tracks)?;
        plan.writes.push(Write {
            collection,
            key,
            expected: None,
            value,
        });
    }
    plan.writes.push(Write {
        collection,
        key: marker.into(),
        expected: None,
        value: binding.as_ref().to_vec(),
    });
    plan.summary.status = Status::Ready;
    Ok(plan)
}

pub struct Preview {
    transaction: u64,
    selection: Selection,
    source: Version,
    fingerprint: Digest,
    session: u64,
    destination: FileStamp,
    revision: u64,
    summary: Report,
}

fn read_report(
    source: &Path,
    db: &Database<'_>,
    selection: Selection,
) -> Result<(u64, Snapshot, Report)> {
    let revision = db.revision()?;
    let snapshot = selection.read(source, db)?;
    let summary = plan(db, selection, &snapshot.bytes)?.summary;
    snapshot.verify()?;
    if db.revision()? != revision {
        return Err(TargetChanged);
    }
    Ok((revision, snapshot, summary))
}

/// A read-only database is sufficient. A subsequent import requires a fresh
/// preview in its own profile session, even if every item is now registered.
pub fn inspect(source: &Path, db: &Database<'_>, selection: Selection) -> Result<Report> {
    let (_, _, report) = read_report(source, db, selection)?;
    Ok(report)
}

pub fn preview(source: &Path, db: &Database<'_>, selection: Selection) -> Result<Preview> {
    let destination = db.writable_stamp()?;
    let (revision, snapshot, summary) = read_report(source, db, selection)?;
    if db.writable_stamp()? != destination {
        return Err(TargetChanged);
    }
    Ok(Preview {
        transaction: next_session()?,
        selection,
        source: snapshot.version,
        fingerprint: digest::digest(&SHA256, &snapshot.bytes),
        session: db.session_id(),
        destination,
        revision,
        summary,
    })
}

impl Preview {
    pub fn source(&self) -> &Path {
        &self.source.identity.root
    }
    pub fn source_bytes(&self) -> u64 {
        self.summary.source_bytes
    }
    pub fn transaction_id(&self) -> u64 {
        self.transaction
    }
    pub fn status(&self) -> Status {
        self.summary.status
    }
    pub fn items(&self) -> usize {
        self.summary.items
    }
    pub fn offline(&self) -> usize {
        self.summary.offline
    }
    pub fn unmatched(&self) -> usize {
        self.summary.unmatched.len()
    }
    pub fn report(&self) -> &Report {
        &self.summary
    }
    pub fn duplicates(&self) -> usize {
        self.summary.duplicates
    }
    pub fn cancel(self) {
        drop(self);
    }

    pub fn confirm(&mut self, db: &mut Database<'_>) -> Result<Outcome> {
        let result = self.checked_confirm(db);
        match result {
            Ok(_) => {
                self.summary.status = Status::AlreadyMatches;
                self.destination = db.writable_stamp()?;
                self.revision = db.revision()?;
            }
            Err(Conflict) => self.summary.status = Status::Conflict,
            Err(_) => self.summary.status = Status::Expired,
        }
        result
    }

    fn checked_confirm(&self, db: &mut Database<'_>) -> Result<Outcome> {
        if self.status() == Status::Expired {
            return Err(Expired);
        }
        if self.session != db.session_id()
            || self.destination != db.writable_stamp()?
            || self.revision != db.revision()?
        {
            return Err(TargetChanged);
        }
        let snapshot = self.selection.read(self.source(), db)?;
        if snapshot.version != self.source
            || digest::digest(&SHA256, &snapshot.bytes).as_ref() != self.fingerprint.as_ref()
        {
            return Err(SourceChanged);
        }
        let plan = plan(db, self.selection, &snapshot.bytes)?;
        snapshot.verify()?;
        if plan.summary != self.summary || self.destination != db.writable_stamp()? {
            return Err(TargetChanged);
        }
        match self.status() {
            Status::AlreadyMatches => return Ok(Outcome::AlreadyMatches),
            Status::Conflict => return Err(Conflict),
            Status::Expired => return Err(Expired),
            Status::Ready => {}
        }
        let changes = plan
            .writes
            .iter()
            .map(|write| Change {
                collection: write.collection,
                key: &write.key,
                value: &write.value,
                expected: write.expected,
            })
            .collect::<Vec<_>>();
        let mut blocked = None;
        db.commit_checked(self.session, &changes, || {
            blocked = snapshot.verify().err();
            if blocked.is_some() {
                Err(DbError::Stale)
            } else {
                Ok(())
            }
        })
        .map_err(|err| blocked.unwrap_or_else(|| err.into()))?;
        Ok(Outcome::Imported)
    }
}
