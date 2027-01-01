//! Select frozen media records independently. Only an unambiguous
//! URI already indexed in this profile can be attached. An unavailable row
//! keeps its existing identity. Never open a path, URL or plugin from a row.
mod frozen;
mod metadata;

pub use frozen::UnmatchedReason;
pub(super) use frozen::local_uri_into;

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
use iris_base::{
    bounded_json,
    fs_util::FileStamp,
    text::{has_control_or_bidi, hex_encode},
};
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
pub const QUEUE_LIST: &str = "Iris 0.0.67";
pub const RECENT_LIST: &str = "Iris 0.0.67 · 最近打开";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    Favorites,
    Progress,
    Recent,
    Queue,
    Annotations,
    FolderSkips,
}

impl Selection {
    fn read(self, source: &Path, db: &Database<'_>) -> Result<Snapshot> {
        use metadata::{ANNOTATION_BYTES, FOLDER_BYTES};
        let (name, lock, limit) = match self {
            Self::Favorites | Self::Progress => ("records.tsv", "records.lock", 16 << 20),
            Self::Recent => ("recent.tsv", "records.lock", 4 << 20),
            Self::Queue => ("queue.json", "queue.lock", QUEUE_BYTES),
            Self::Annotations => ("annotations.json", "annotations.lock", ANNOTATION_BYTES),
            Self::FolderSkips => ("folder-skips.json", "folder-skips.lock", FOLDER_BYTES),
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
    if selection == Selection::Recent {
        return frozen::recent(bytes).ok_or(InvalidSource);
    }
    if selection == Selection::Favorites {
        let favs = frozen::favorites(bytes).ok_or(InvalidSource)?;
        return Ok(favs
            .into_iter()
            .map(|(row, uri)| SourceRow {
                row,
                uri,
                title: None,
            })
            .collect());
    }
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
            let ok = matches!(row.kind.as_str(), "video" | "photo" | "audio")
                && !row.uri.is_empty()
                && row.uri.len() <= 8192
                && !has_control_or_bidi(&row.uri)
                && !has_control_or_bidi(&row.title)
                && (row.title.is_empty() || valid_label(&row.title));
            ok.then_some(SourceRow {
                row: index + 1,
                uri: row.uri,
                title: (!row.title.is_empty()).then_some(row.title),
            })
            .ok_or(InvalidSource)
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
    playlist_copy: Option<PlaylistCopy>,
}

/// Compare by occurrence and order. The generated name and counts can be
/// shown without disclosing private titles, file paths or the local list name.
#[derive(PartialEq, Eq)]
pub struct PlaylistCopy {
    pub name: String,
    pub current_rows: usize,
    pub renamed: bool,
    /// One-based positions with different titles, media, order or presence.
    pub changed_positions: Vec<usize>,
    /// Encoded keys and values, excluding database and filesystem overhead.
    pub write_bytes: u64,
}

impl Plan {
    fn playlist(
        &mut self,
        db: &Database<'_>,
        mut marker: String,
        mut name: String,
        tracks: Vec<Track>,
        binding: &[u8],
        offer_copy: bool,
    ) -> Result<()> {
        let collection = Collection::Queue;
        if let Some(original) = db.get(collection, &marker)? {
            // Never adopt a same-named list or recreate a removed one.
            let Some(current) = PlaylistStore::open(db, PlaylistId(original.revision))? else {
                return Ok(());
            };
            if original.value.len() != binding.len() {
                return Err(DbError::Corrupt.into());
            }
            let rows = current.list().rows();
            let renamed = current.list().name() != name;
            let changed_positions: Vec<_> = (0..rows.len().max(tracks.len()))
                .filter(|&i| rows.get(i).map(|row| &row.track) != tracks.get(i))
                .map(|i| i + 1)
                .collect();
            if original.value == binding && !renamed && changed_positions.is_empty() {
                self.summary.status = Status::AlreadyMatches;
                return Ok(());
            }
            if !offer_copy || tracks.is_empty() {
                return Ok(());
            }
            // A retry may see reformatted JSON or a renamed primary list.
            // Only the selected occurrences, media revisions and titles
            // identify this independent copy, never either file's timestamp.
            let mut content = digest::Context::new(&SHA256);
            content.update(binding);
            for track in &tracks {
                let title = track.title.as_deref().unwrap_or_default().as_bytes();
                content.update(&(title.len() as u64).to_be_bytes());
                content.update(title);
            }
            marker = format!("{marker}/{}", hex_encode(content.finish().as_ref()));
            let prior = db.get(collection, &marker)?;
            let id = match &prior {
                Some(record) => record.revision,
                None => db.revision()?.checked_add(1).ok_or(DbError::Limit)?,
            };
            name = format!("{name} ({id})");
            self.playlist_copy = Some(PlaylistCopy {
                name: name.clone(),
                current_rows: rows.len(),
                renamed,
                changed_positions,
                write_bytes: 0,
            });
            if let Some(record) = prior {
                if record.value == binding
                    && PlaylistStore::open(db, PlaylistId(id))?.is_some_and(|store| {
                        store.list().name() == name
                            && store
                                .list()
                                .rows()
                                .iter()
                                .map(|row| &row.track)
                                .eq(tracks.iter())
                    })
                {
                    self.summary.status = Status::AlreadyMatches;
                }
                return Ok(());
            }
        }
        if tracks.is_empty() {
            self.summary.status = Status::AlreadyMatches;
            return Ok(());
        }
        if PlaylistStore::catalog(db)?
            .iter()
            .any(|l| l.name.eq_ignore_ascii_case(&name))
        {
            return Ok(());
        }
        let (key, value) = PlaylistStore::prepare_create(db, name, tracks)?;
        if let Some(copy) = &mut self.playlist_copy {
            copy.write_bytes = (key.len() + value.len() + marker.len() + binding.len()) as u64;
        }
        self.writes.push(Write {
            collection,
            key,
            expected: None,
            value,
        });
        self.writes.push(Write {
            collection,
            key: marker,
            expected: None,
            value: binding.to_vec(),
        });
        self.summary.status = Status::Ready;
        Ok(())
    }
}

fn index_wanted_uris<'a>(
    library: &'a LibraryIndex,
    wanted: &HashSet<&str>,
) -> HashMap<String, Option<(&'a iris_core::library::Entry, [u8; 32])>> {
    let mut indexed = HashMap::new();
    if wanted.is_empty() {
        return indexed;
    }
    let tails: HashSet<&[u8]> = wanted
        .iter()
        .map(|u| u.rsplit('/').next().unwrap_or("").as_bytes())
        .collect();
    let mut uri = String::with_capacity(128);
    for entry in library.view().entries() {
        if let Location::Local(file) = &entry.location {
            if let Some(tail) = frozen::ascii_uri_tail(&file.path)
                && !tails.contains(tail)
            {
                continue;
            }
            if frozen::local_uri_into(&file.path, &mut uri) && wanted.contains(uri.as_str()) {
                if let Some(slot) = indexed.get_mut(uri.as_str()) {
                    *slot = None;
                } else {
                    indexed.insert(uri.clone(), Some((entry, file.digest)));
                }
            }
        }
    }
    indexed
}

pub(super) fn unresolved_reason<V>(
    indexed: &HashMap<String, Option<V>>,
    uri: &str,
) -> UnmatchedReason {
    if indexed.contains_key(uri) {
        UnmatchedReason::Ambiguous
    } else {
        frozen::absent(uri)
    }
}

pub(super) fn library(db: &Database<'_>) -> Result<LibraryIndex> {
    LibraryIndex::open(db).map_err(|error| match error {
        IndexError::Database(err) => ImportError::from(err),
        _ => ImportError::Database(DbError::Corrupt),
    })
}

fn plan(db: &Database<'_>, selection: Selection, bytes: &[u8], offer_copy: bool) -> Result<Plan> {
    let library = library(db)?;
    let (marker, list_name) = match selection {
        Selection::Annotations => return metadata::annotations(db, &library, bytes),
        Selection::FolderSkips => return metadata::skips(db, &library, bytes),
        Selection::Progress => return metadata::progress(db, &library, bytes),
        Selection::Favorites => ("legacy/favorites", None),
        Selection::Queue => ("legacy/queue", Some(QUEUE_LIST)),
        Selection::Recent => ("legacy/recent", Some(RECENT_LIST)),
    };
    let rows = rows(selection, bytes)?;
    let wanted: HashSet<_> = rows.iter().map(|row| row.uri.as_str()).collect();
    let indexed = index_wanted_uris(&library, &wanted);
    let mut summary = Report {
        status: Status::Conflict,
        source_bytes: bytes.len() as u64,
        items: rows.len(),
        duplicates: rows.len() - wanted.len(),
        unmatched: Vec::new(),
        offline: 0,
    };
    drop(wanted);
    let (mut tracks, mut all_fav, mut bind) = (Vec::new(), true, digest::Context::new(&SHA256));
    for SourceRow { row, uri, title } in rows {
        let Some(Some((entry, _))) = indexed.get(&uri) else {
            summary.unmatched.push(Unmatched {
                row,
                reason: unresolved_reason(&indexed, &uri),
            });
            continue;
        };
        summary.offline += usize::from(!entry.available);
        all_fav &= entry.favorite;
        let media = entry.key;
        bind.update(&media.content.0.to_be_bytes());
        bind.update(&media.revision.0.to_be_bytes());
        tracks.push(Track { media, title });
    }
    let mut plan = Plan {
        summary,
        writes: Vec::new(),
        playlist_copy: None,
    };
    if !plan.summary.unmatched.is_empty() {
        return Ok(plan);
    }
    let binding = bind.finish();
    if let Some(name) = list_name {
        plan.playlist(
            db,
            marker.into(),
            name.into(),
            tracks,
            binding.as_ref(),
            offer_copy,
        )?;
        return Ok(plan);
    }
    let collection = Collection::Library;
    if let Some(record) = db.get(collection, marker)? {
        if record.value == binding.as_ref() && all_fav {
            plan.summary.status = Status::AlreadyMatches;
        }
        return Ok(plan);
    }
    if all_fav {
        plan.summary.status = Status::AlreadyMatches;
        return Ok(plan);
    }
    for (key, row) in library.favorite_changes(db, tracks.iter().map(|t| t.media))? {
        plan.writes.push(Write {
            collection,
            key,
            expected: Some(row.revision),
            value: row.value,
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
    playlist_copy: Option<PlaylistCopy>,
}

fn read_report(
    source: &Path,
    db: &Database<'_>,
    selection: Selection,
    offer_copy: bool,
) -> Result<(u64, Snapshot, Plan)> {
    let revision = db.revision()?;
    let snapshot = selection.read(source, db)?;
    let plan = plan(db, selection, &snapshot.bytes, offer_copy)?;
    snapshot.verify()?;
    if db.revision()? != revision {
        return Err(TargetChanged);
    }
    Ok((revision, snapshot, plan))
}

/// A read-only database is sufficient. A subsequent import requires a fresh
/// preview in its own profile session, even if every item is now registered.
pub fn inspect(source: &Path, db: &Database<'_>, selection: Selection) -> Result<Report> {
    let (_, _, plan) = read_report(source, db, selection, false)?;
    Ok(plan.summary)
}

pub fn preview(source: &Path, db: &Database<'_>, selection: Selection) -> Result<Preview> {
    review(source, db, selection, false)
}

/// For an interactive review that can display the proposed separate list
/// and ask for explicit confirmation. No other conflict can be converted.
pub fn preview_with_playlist_copy(
    source: &Path,
    db: &Database<'_>,
    selection: Selection,
) -> Result<Preview> {
    review(source, db, selection, true)
}

fn review(
    source: &Path,
    db: &Database<'_>,
    selection: Selection,
    offer_copy: bool,
) -> Result<Preview> {
    let destination = db.writable_stamp()?;
    let (revision, snapshot, plan) = read_report(source, db, selection, offer_copy)?;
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
        summary: plan.summary,
        playlist_copy: plan.playlist_copy,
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
    pub fn playlist_copy(&self) -> Option<&PlaylistCopy> {
        self.playlist_copy.as_ref()
    }
    pub fn duplicates(&self) -> usize {
        self.summary.duplicates
    }

    pub fn cancel(self) {}

    pub fn confirm(&mut self, db: &mut Database<'_>) -> Result<Outcome> {
        let result = self.checked_confirm(db);
        match result {
            Ok(_) => {
                self.summary.status = Status::AlreadyMatches;
                if let Some(copy) = &mut self.playlist_copy {
                    copy.write_bytes = 0;
                }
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
        let plan = plan(
            db,
            self.selection,
            &snapshot.bytes,
            self.playlist_copy.is_some(),
        )?;
        snapshot.verify()?;
        if plan.summary != self.summary
            || self.playlist_copy != plan.playlist_copy
            || self.destination != db.writable_stamp()?
        {
            return Err(TargetChanged);
        }
        match self.status() {
            Status::AlreadyMatches => return Ok(Outcome::AlreadyMatches),
            Status::Conflict => return Err(Conflict),
            Status::Expired => return Err(Expired),
            Status::Ready => {}
        }
        let changes: Vec<_> = plan
            .writes
            .iter()
            .map(|w| Change {
                collection: w.collection,
                key: &w.key,
                value: &w.value,
                expected: w.expected,
            })
            .collect();
        let mut blocked = None;
        db.commit_checked(self.session, &changes, || {
            blocked = snapshot.verify().err();
            blocked.is_none().then_some(()).ok_or(DbError::Stale)
        })
        .map_err(|err| blocked.unwrap_or_else(|| err.into()))?;
        Ok(Outcome::Imported)
    }
}
