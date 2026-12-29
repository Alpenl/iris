//! Fail-closed persistent playback queue store (`<data_dir>/queue.json`).
//!
//! Uses `bounded_json::decode` + `#[serde(deny_unknown_fields)]` with strict byte and item
//! caps. If an existing `queue.json` cannot be read or fails validation, `write_blocked` is
//! set so subsequent queue mutations never overwrite the corrupt file on disk.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use iris_base::net::http_client::validate_stream_url;
use serde::Deserialize;

use crate::bounded_json::{self, BoundedJsonError};
use crate::catalog::{PlayQueue, QueueItem, QueueOrder};
use crate::fs_util::{self, FileStamp};
use crate::library::Kind;
use crate::media_uri::{MediaUri, has_malformed_percent_escape, starts_with_known_scheme};
use crate::playlist::{is_clean_title, is_forbidden_export_char, sanitize_single_line_title};
use crate::profile_restore::{StoreWriteLock, guard_store_write};
use crate::write_guard::WriteGuard;

/// Allow long, percent-encoded file URIs while bounding the entire snapshot.
pub const MAX_QUEUE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum persisted items in `queue.json`.
pub const MAX_QUEUE_ITEMS: usize = 10_000;

const QUEUE_SCHEMA_VERSION: u32 = 1;
const MAX_URI_BYTES: usize = 8192;
const MAX_TITLE_BYTES: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueStoreError {
    TooLarge,
    QuotaExceeded,
    InvalidSchema,
    WriteBlocked,
    Io,
}

impl fmt::Display for QueueStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("queue file exceeds byte limit"),
            Self::QuotaExceeded => f.write_str("queue exceeds item or byte quota"),
            Self::InvalidSchema => f.write_str("queue file has invalid JSON or schema"),
            Self::WriteBlocked => {
                f.write_str("queue writes are blocked to preserve unreadable or corrupt queue.json")
            }
            Self::Io => f.write_str("queue store I/O error"),
        }
    }
}

impl std::error::Error for QueueStoreError {}

impl From<BoundedJsonError> for QueueStoreError {
    fn from(value: BoundedJsonError) -> Self {
        match value {
            BoundedJsonError::QuotaExceeded => Self::TooLarge,
            BoundedJsonError::Invalid => Self::InvalidSchema,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedQueueItem {
    uri: String,
    title: String,
    kind: Kind,
}

/// Reads keep the original URI text until all byte and character limits pass.
#[derive(Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct PersistedQueue<T = Vec<PersistedQueueItem>> {
    version: u32,
    order: QueueOrder,
    items: T,
}

#[derive(Clone, Debug)]
enum SavedRow {
    Removed,
    Changed(String, Kind),
}

type SavedDifferences = HashMap<MediaUri, SavedRow>;

/// Live queues stay independent. For a merged snapshot remember only the
/// differences from this window's rows at its last successful save.
#[derive(Clone, Debug, Default)]
enum DiskBaseline {
    #[default]
    Missing,
    Local(Option<FileStamp>),
    Merged(SavedDifferences),
}

impl DiskBaseline {
    fn difference(&self, uri: &MediaUri) -> Option<(&MediaUri, &SavedRow)> {
        match self {
            Self::Merged(rows) => rows.get_key_value(uri),
            _ => None,
        }
    }

    /// Seeing a deletion detaches the old occurrence immediately, even when
    /// the pending edit cannot be published. No other edits are acknowledged.
    fn observe_removal(&mut self, uri: &MediaUri) {
        if let Self::Merged(rows) = self {
            rows.insert(uri.clone(), SavedRow::Removed);
        } else {
            *self = Self::Merged(HashMap::from([(uri.clone(), SavedRow::Removed)]));
        }
    }
}

/// Fail-closed persistence handle for [`PlayQueue`] (`queue.json`).
#[derive(Clone, Debug, Default)]
pub struct QueueStore {
    items: Vec<QueueItem>,
    order: QueueOrder,
    backing_path: Option<PathBuf>,
    write_guard: WriteGuard,
    disk: DiskBaseline,
    // Derived only from our last sanitized local publication, never disk input.
    encoded: EncodedQueue,
}

impl QueueStore {
    pub fn load_from(path: &Path) -> Self {
        let (mut store, _) = Self::read_validated(path);
        crate::catalog::retain_first_by_key(&mut store.items, |item| &item.uri);
        store
    }

    /// Rebuild the live queue and its persistence baseline together. The URI
    /// index already keeps the first occurrence, so a second hash pass is
    /// unnecessary. Only the returned, unedited queue can reuse this status.
    pub fn restore_from(path: &Path) -> (Self, PlayQueue, bool) {
        let (mut store, synced) = Self::read_validated(path);
        let queue = store.to_play_queue();
        if queue.len() != store.items.len() {
            store.items = queue.items().to_vec();
        }
        (store, queue, synced)
    }

    // Validate every row before choosing the index used to keep the first URI.
    // This intermediate list can contain duplicates and never leaves the two loaders.
    fn read_validated(path: &Path) -> (Self, bool) {
        let mut store = Self {
            backing_path: Some(path.to_path_buf()),
            ..Self::default()
        };
        match read_queue_file(path) {
            Ok(snapshot) => {
                store.items = snapshot.items;
                store.order = snapshot.order;
                if snapshot.stamp.is_some() {
                    store.disk = DiskBaseline::Local(snapshot.stamp);
                }
                (store, !snapshot.needs_cleanup)
            }
            Err(err) => {
                log::warn!(
                    "loading queue from {} failed ({err}); keeping file intact and blocking writes",
                    path.display()
                );
                store.write_guard = WriteGuard::load_error();
                (store, false)
            }
        }
    }

    pub fn is_write_blocked(&self) -> bool {
        self.write_guard.is_blocked()
    }

    fn require_writable(&self) -> Result<(), QueueStoreError> {
        if self.is_write_blocked() {
            return Err(QueueStoreError::WriteBlocked);
        }
        Ok(())
    }

    pub fn backing_path(&self) -> Option<&Path> {
        self.backing_path.as_deref()
    }

    pub fn items(&self) -> &[QueueItem] {
        &self.items
    }

    pub fn order(&self) -> QueueOrder {
        self.order
    }

    /// Reconstructs a live [`PlayQueue`] from the persisted snapshot.
    pub fn to_play_queue(&self) -> PlayQueue {
        let mut queue = PlayQueue::new();
        queue.extend(self.items.iter().cloned());
        queue.set_order(self.order);
        queue
    }

    /// Synchronizes `queue` to disk if its persistable state changed since the last load/save.
    ///
    /// Returns `Ok(true)` if `queue.json` was written, `Ok(false)` if unchanged or in-memory,
    /// and `Err(QueueStoreError::WriteBlocked)` if writes are blocked due to prior load failure.
    pub fn sync_from_queue(&mut self, queue: &PlayQueue) -> Result<bool, QueueStoreError> {
        self.require_writable()?;
        if queue.order() == self.order
            && queue.len() == self.items.len()
            && self.items.iter().zip(queue.items()).all(|(saved, live)| {
                same_row(saved, live) && is_clean_title(&saved.title, MAX_TITLE_BYTES)
            })
        {
            return Ok(false);
        }
        self.sync_items(
            filter_persistable_items(queue.items().iter())?,
            queue.order(),
            false,
            write_persisted_queue,
        )
    }

    /// A replacement is all-or-nothing: dropping even one private/invalid identity
    /// would silently turn a successful replacement into a different playlist.
    pub fn sync_replacement(
        &mut self,
        queue: &PlayQueue,
        private: bool,
    ) -> Result<(), QueueStoreError> {
        let items = complete_persistable_items(queue.items().iter())?;
        if !private {
            // The caller will discard live history on success. Even an identical
            // replacement must check the current restart file under the lock.
            self.require_writable()?;
            self.sync_items(items, queue.order(), true, write_persisted_queue)?;
        }
        Ok(())
    }

    fn sync_items(
        &mut self,
        next_items: Vec<QueueItem>,
        next_order: QueueOrder,
        verify_unchanged: bool,
        publish: impl FnOnce(
            &Path,
            &[u8],
            Option<FileStamp>,
        ) -> Result<(Option<FileStamp>, bool), QueueStoreError>,
    ) -> Result<bool, QueueStoreError> {
        let changed = self.order != next_order || !same_rows(&self.items, &next_items);
        if !changed && !verify_unchanged {
            return Ok(false);
        }
        let Some(path) = self.backing_path.as_deref() else {
            self.items = next_items;
            self.order = next_order;
            return Ok(false);
        };
        // Windows have independent live queues but one restart file. Apply only
        // this window's changes to the latest disk state under the writer lock.
        let _lock = lock_queue(path)?;
        let (snapshot, original) = match &self.disk {
            DiskBaseline::Missing if matches!(FileStamp::read(path), Ok(None)) => (None, None),
            DiskBaseline::Local(Some(known)) if FileStamp::verify(path, Some(known)).is_ok() => {
                (None, Some(*known))
            }
            _ => {
                let mut snapshot =
                    read_queue_file(path).inspect_err(|_| self.write_guard.mark_load_error())?;
                crate::catalog::retain_first_by_key(&mut snapshot.items, |item| &item.uri);
                (Some((snapshot.items, snapshot.order)), snapshot.stamp)
            }
        };
        let mut encoded = EncodedQueue::default();
        let (baseline, written) = match snapshot {
            Some((disk, disk_order))
                if disk_order != self.order
                    || !same_rows(&disk, &self.items)
                    || matches!(self.disk, DiskBaseline::Merged(_)) =>
            {
                // Verification alone must retain the titles and removals actually seen.
                if !changed {
                    self.disk =
                        DiskBaseline::Merged(row_differences(&self.items, &disk, &self.disk));
                    return Ok(false);
                }
                let order = if next_order == self.order {
                    disk_order
                } else {
                    next_order
                };
                let (merged, differences) =
                    merge_window_edits(&self.items, &next_items, disk, &mut self.disk)?;
                let snapshot = self.encode_queue(&merged, order)?;
                let (version, written) = publish(path, &snapshot.bytes, original)?;
                let baseline = if differences.is_empty()
                    && order == next_order
                    && same_rows(&merged, &next_items)
                {
                    DiskBaseline::Local(version)
                } else {
                    DiskBaseline::Merged(differences)
                };
                (baseline, written)
            }
            _ if changed => {
                encoded = self.encode_queue(&next_items, next_order)?;
                let (version, written) = publish(path, &encoded.bytes, original)?;
                (DiskBaseline::Local(version), written)
            }
            Some(_) => {
                self.disk = DiskBaseline::Local(original);
                return Ok(false);
            }
            None => return Ok(false),
        };
        // Keep the local baseline. Otherwise the next local edit would look like
        // an explicit deletion of everything added by a sibling.
        self.items = next_items;
        self.order = next_order;
        self.disk = baseline;
        self.encoded = encoded;
        Ok(written)
    }

    /// Explicitly writes `queue` to `path` unless this store is `write_blocked`.
    pub fn save_to(&self, path: &Path, queue: &PlayQueue) -> Result<(), QueueStoreError> {
        self.require_writable()?;
        let items = filter_persistable_items(queue.items().iter())?;
        // The target may differ from the file we loaded. Always validate it under its lock.
        let _lock = lock_queue(path)?;
        let original = read_queue_file(path)
            .map_err(|_| QueueStoreError::WriteBlocked)?
            .stamp;
        let snapshot = self.encode_queue(&items, queue.order())?;
        write_persisted_queue(path, &snapshot.bytes, original).map(|_| ())
    }
}

impl super::Store {
    /// Backing data directory associated with this store, when loaded from disk.
    pub fn backing_dir(&self) -> Option<&Path> {
        self.backing_dir.as_deref()
    }
}

#[derive(Default)]
struct ReadQueueSnapshot {
    items: Vec<QueueItem>,
    order: QueueOrder,
    stamp: Option<FileStamp>,
    needs_cleanup: bool,
}

pub(super) fn validate_persisted_bytes(bytes: &[u8]) -> Result<(), String> {
    decode_queue(bytes).map(|_| ()).map_err(|e| e.to_string())
}

fn read_queue_file(path: &Path) -> Result<ReadQueueSnapshot, QueueStoreError> {
    let snapshot = fs_util::read_stamped_file_bounded(path, MAX_QUEUE_BYTES).map_err(|err| {
        if err.kind() == std::io::ErrorKind::InvalidData {
            QueueStoreError::TooLarge
        } else {
            QueueStoreError::Io
        }
    })?;
    let Some((bytes, version)) = snapshot else {
        return Ok(ReadQueueSnapshot::default());
    };
    let mut decoded = decode_queue(&bytes)?;
    decoded.stamp = Some(version);
    Ok(decoded)
}

fn decode_queue(bytes: &[u8]) -> Result<ReadQueueSnapshot, QueueStoreError> {
    let persisted: PersistedQueue = bounded_json::decode(bytes, MAX_QUEUE_BYTES)?;
    if persisted.version != QUEUE_SCHEMA_VERSION {
        return Err(QueueStoreError::InvalidSchema);
    }
    if persisted.items.len() > MAX_QUEUE_ITEMS {
        return Err(QueueStoreError::QuotaExceeded);
    }
    let mut items = Vec::with_capacity(persisted.items.len());
    let mut needs_cleanup = false;
    for raw in persisted.items {
        if raw.uri.is_empty()
            || raw.uri.len() > MAX_URI_BYTES
            || raw.title.len() > MAX_TITLE_BYTES
            // The serializer preserves literal '%' in plain relative filenames.
            || (has_malformed_percent_escape(&raw.uri) && starts_with_known_scheme(&raw.uri))
            || has_forbidden_encoded_uri_char(&raw.uri)
        {
            return Err(QueueStoreError::InvalidSchema);
        }
        let uri = MediaUri::parse(&raw.uri);
        if !is_persistable_uri(&uri) {
            return Err(QueueStoreError::InvalidSchema);
        }
        // The common path validates controls, whitespace and the title budget
        // in one pass. Never normalize a sibling window's baseline on read.
        let mut title = raw.title;
        if !is_clean_title(&title, MAX_TITLE_BYTES) {
            if title.chars().any(is_forbidden_export_char) {
                return Err(QueueStoreError::InvalidSchema);
            }
            if title.trim().is_empty() {
                title = uri.display_name();
            }
            needs_cleanup = true;
        }
        items.push(QueueItem::new(uri, title, raw.kind));
    }
    Ok(ReadQueueSnapshot {
        items,
        order: persisted.order,
        stamp: None,
        needs_cleanup,
    })
}

fn merge_window_edits(
    base: &[QueueItem],
    local: &[QueueItem],
    disk: Vec<QueueItem>,
    baseline: &mut DiskBaseline,
) -> Result<(Vec<QueueItem>, SavedDifferences), QueueStoreError> {
    enum Place<'a> {
        Added(&'a QueueItem),
        Retained(usize),
        Omitted,
    }
    // Index both windows once. The first writer owns simultaneous additions.
    let mut positions = HashMap::with_capacity(local.len().max(disk.len()));
    let mut mine: Vec<_> = local.iter().map(Place::Added).collect();
    let mut theirs: Vec<_> = disk.iter().map(Place::Added).collect();
    for (i, row) in local.iter().enumerate() {
        positions.insert(&row.uri, (Some(i), None));
    }
    for (j, row) in disk.iter().enumerate() {
        let (i, current) = positions.entry(&row.uri).or_default();
        *current = Some(j);
        if let Some(i) = *i {
            mine[i] = Place::Omitted;
        }
    }
    let mut retained = Vec::with_capacity(base.len().min(local.len()).min(disk.len()));
    for before in base {
        let uri = &before.uri;
        let (local_index, disk_index) = positions.get(uri).copied().unwrap_or_default();
        if let Some(i) = local_index {
            mine[i] = Place::Omitted;
        }
        // A re-added occurrence stays independent of its detached predecessor.
        let previous = baseline.difference(uri);
        if matches!(previous, Some((_, SavedRow::Removed))) {
            continue;
        }
        let Some(j) = disk_index else {
            baseline.observe_removal(uri);
            continue;
        };
        let Some(i) = local_index else {
            theirs[j] = Place::Omitted;
            continue;
        };
        let (next, existing) = (&local[i], &disk[j]);
        let unchanged = match previous {
            Some((saved_uri, SavedRow::Changed(title, kind))) => {
                existing.title == *title
                    && existing.kind == *kind
                    && same_uri_text(saved_uri, &existing.uri)
            }
            _ => same_row(existing, before),
        };
        mine[i] = Place::Retained(retained.len());
        theirs[j] = Place::Retained(retained.len());
        retained.push(if !same_row(next, before) && unchanged {
            next
        } else {
            existing
        });
    }
    drop(positions);

    // New runs stay with their surviving predecessor, except for appends
    // after the final survivor, which stay at the end even after a reorder.
    let mut groups = vec![Vec::new(); retained.len() + 1];
    let mut tail = Vec::new();
    let mut split = |places: Vec<_>| {
        let mut order = Vec::with_capacity(retained.len());
        let mut group = 0;
        for place in places {
            match place {
                Place::Retained(rank) => {
                    order.push(rank);
                    group = rank + 1;
                }
                Place::Added(item) if order.len() == retained.len() => tail.push(item),
                Place::Added(item) => groups[group].push(item),
                Place::Omitted => {}
            }
        }
        order
    };
    let mut merged_order = split(theirs);
    let local_order = split(mine);
    // A prefix is complete once neither permutation crosses its end.
    // Independent moves compose. On overlapping moves the current writer wins.
    let mut start = 0;
    let mut end = 0;
    let mut moved = false;
    for (i, &rank) in local_order.iter().enumerate() {
        end = end.max(rank).max(merged_order[i]);
        moved |= rank != i;
        if i == end {
            if moved {
                merged_order[start..=i].copy_from_slice(&local_order[start..=i]);
            }
            start = i + 1;
            moved = false;
        }
    }

    let mut merged = Vec::with_capacity(local.len().max(disk.len()));
    merged.append(&mut groups[0]);
    for rank in merged_order {
        merged.push(retained[rank]);
        merged.append(&mut groups[rank + 1]);
    }
    merged.append(&mut tail);
    // Bound derived titles and encoded URIs before tracking the exact values saved.
    let merged = complete_persistable_items(merged.into_iter())?;
    let differences = row_differences(local, &merged, baseline);
    Ok((merged, differences))
}

fn row_differences(
    local: &[QueueItem],
    disk: &[QueueItem],
    previous: &DiskBaseline,
) -> SavedDifferences {
    let mut changes = SavedDifferences::new();
    if !matches!(previous, DiskBaseline::Merged(_)) && same_rows(local, disk) {
        return changes;
    }
    let mut local: HashMap<_, _> = local.iter().map(|row| (&row.uri, row)).collect();
    for row in disk {
        // A re-add after an observed deletion belongs to the other window.
        if matches!(previous.difference(&row.uri), Some((_, SavedRow::Removed))) {
            continue;
        }
        if local
            .remove(&row.uri)
            .is_some_and(|item| !same_row(item, row))
        {
            changes.insert(
                row.uri.clone(),
                SavedRow::Changed(row.title.clone(), row.kind),
            );
        }
    }
    changes.extend(
        local
            .into_keys()
            .map(|uri| (uri.clone(), SavedRow::Removed)),
    );
    changes
}

fn lock_queue(path: &Path) -> Result<StoreWriteLock, QueueStoreError> {
    let lock = fs_util::lock_file(&path.with_extension("lock"))
        .map(StoreWriteLock)
        .map_err(|_| QueueStoreError::Io)?;
    guard_store_write(path).map_err(|_| QueueStoreError::WriteBlocked)?;
    Ok(lock)
}

fn matches_snapshot(
    path: &Path,
    version: &FileStamp,
    bytes: &[u8],
) -> Result<bool, QueueStoreError> {
    let (file, actual) = fs_util::open_stamped_file(path)
        .map_err(|_| QueueStoreError::Io)?
        .ok_or(QueueStoreError::Io)?;
    if &actual != version {
        return Err(QueueStoreError::Io);
    }
    fs_util::file_matches_bytes(file, bytes).map_err(|_| QueueStoreError::Io)
}

/// Only our serializer can create these ranges. The source file may contain
/// noncanonical URIs and titles, and is never a source of raw JSON.
#[derive(Clone, Debug, Default)]
struct EncodedQueue {
    bytes: Box<[u8]>,
    rows: Vec<std::ops::Range<usize>>,
}

impl QueueStore {
    fn encode_queue(
        &self,
        items: &[QueueItem],
        order: QueueOrder,
    ) -> Result<EncodedQueue, QueueStoreError> {
        let mut bytes = Vec::with_capacity(self.encoded.bytes.len().max(128));
        let mut rows = Vec::with_capacity(items.len());
        // All values, including the complete row, are encoded by serde_json.
        // The array is streamed so we can record and reuse its element boundaries.
        bytes.extend_from_slice(br#"{"version":"#);
        let invalid = |_| QueueStoreError::InvalidSchema;
        serde_json::to_writer(&mut bytes, &QUEUE_SCHEMA_VERSION).map_err(invalid)?;
        bytes.extend_from_slice(br#","order":"#);
        serde_json::to_writer(&mut bytes, &order).map_err(invalid)?;
        bytes.extend_from_slice(br#","items":["#);
        for (i, item) in items.iter().enumerate() {
            if i != 0 {
                bytes.push(b',');
            }
            let start = bytes.len();
            // During any single insert, deletion or move, every other row
            // remains in place or shifts by exactly one slot.
            let cached = [i, i.wrapping_sub(1), i + 1].into_iter().find_map(|j| {
                let span = self.encoded.rows.get(j)?;
                same_row(&self.items[j], item).then(|| &self.encoded.bytes[span.clone()])
            });
            if let Some(raw) = cached {
                bytes.extend_from_slice(raw);
            } else {
                serde_json::to_writer(&mut bytes, item).map_err(invalid)?;
            }
            // URI and title sizes are already bounded. Charge the actual escaped
            // length of each row, including separators and the closing array/object.
            if bytes.len() > MAX_QUEUE_BYTES - 2 {
                return Err(QueueStoreError::QuotaExceeded);
            }
            rows.push(start..bytes.len());
        }
        bytes.extend_from_slice(b"]}");
        Ok(EncodedQueue {
            bytes: bytes.into_boxed_slice(),
            rows,
        })
    }
}

// The URI index uses path identity. Persistence also keeps the spelling
// chosen by the writer, including dot components and repeated separators.
fn same_uri_text(a: &MediaUri, b: &MediaUri) -> bool {
    match (a, b) {
        (MediaUri::Local(x), MediaUri::Local(y)) => x.as_os_str() == y.as_os_str(),
        (MediaUri::Archive { archive: x, .. }, MediaUri::Archive { archive: y, .. }) => {
            x.as_os_str() == y.as_os_str() && a == b
        }
        _ => a == b,
    }
}

fn same_row(a: &QueueItem, b: &QueueItem) -> bool {
    a.kind == b.kind && a.title == b.title && same_uri_text(&a.uri, &b.uri)
}

fn same_rows(a: &[QueueItem], b: &[QueueItem]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_row(x, y))
}

fn write_persisted_queue(
    path: &Path,
    bytes: &[u8],
    original: Option<FileStamp>,
) -> Result<(Option<FileStamp>, bool), QueueStoreError> {
    // Only the fully encoded snapshot may establish byte equality under the writer lock.
    if let Some(version) = &original
        && version.len() == bytes.len() as u64
        && matches_snapshot(path, version, bytes)?
    {
        FileStamp::verify(path, original.as_ref()).map_err(|_| QueueStoreError::Io)?;
        return Ok((original, false));
    }
    let file = fs_util::atomic_write_at(path, bytes, original.as_ref())
        .map_err(|_| QueueStoreError::Io)?;
    Ok((FileStamp::published(path, file).ok(), true))
}

fn complete_persistable_items<'a>(
    items: impl ExactSizeIterator<Item = &'a QueueItem>,
) -> Result<Vec<QueueItem>, QueueStoreError> {
    let expected = items.len();
    let persisted = filter_persistable_items(items)?;
    if persisted.len() != expected {
        return Err(QueueStoreError::InvalidSchema);
    }
    Ok(persisted)
}

#[inline]
fn has_forbidden_encoded_uri_char(s: &str) -> bool {
    if s.is_ascii() {
        s.bytes().any(|b| b < 0x20 || b == 0x7F)
    } else {
        s.chars().any(is_forbidden_export_char)
    }
}

fn filter_persistable_items<'a>(
    items: impl ExactSizeIterator<Item = &'a QueueItem>,
) -> Result<Vec<QueueItem>, QueueStoreError> {
    let mut out = Vec::with_capacity(items.len().min(MAX_QUEUE_ITEMS));
    // Both PlayQueue and the merged snapshot already have a unique row per URI.
    for item in items {
        if !is_persistable_uri(&item.uri) {
            continue;
        }
        if !item.uri.fits_absolute_file_uri(MAX_URI_BYTES) {
            let Some(len) = item.uri.with_uri_str(|uri| {
                (!uri.is_empty() && !has_forbidden_encoded_uri_char(uri)).then_some(uri.len())
            }) else {
                continue;
            };
            if len > MAX_URI_BYTES {
                return Err(QueueStoreError::QuotaExceeded);
            }
        }
        // Count only persistable entries. Never silently drop the tail.
        if out.len() >= MAX_QUEUE_ITEMS {
            return Err(QueueStoreError::QuotaExceeded);
        }
        let title = sanitize_single_line_title(&item.title, MAX_TITLE_BYTES).unwrap_or_else(|| {
            sanitize_single_line_title(&item.uri.display_name(), MAX_TITLE_BYTES)
                .unwrap_or_else(|| "Media".into())
        });
        out.push(QueueItem::new(item.uri.clone(), title, item.kind));
    }
    Ok(out)
}

fn is_persistable_uri(uri: &MediaUri) -> bool {
    uri.may_share_identity()
        && !uri.has_forbidden_non_local_char()
        && !matches!(uri, MediaUri::HttpUrl(url) if validate_stream_url(url).is_err())
}

#[cfg(test)]
mod tests {
    use super::{FileStamp, MAX_QUEUE_BYTES, MAX_QUEUE_ITEMS, QueueStore, QueueStoreError};
    use crate::catalog::{PlayQueue, QueueItem, QueueOrder};
    use crate::library::Kind;
    use crate::media_uri::MediaUri;
    use crate::test_util::TestDir;
    use std::path::PathBuf;

    fn item(name: &str) -> QueueItem {
        QueueItem::new(
            MediaUri::HttpUrl(format!("https://example.com/{name}.mp4")),
            name,
            Kind::Video,
        )
    }

    fn rows(names: &str) -> Vec<QueueItem> {
        names.chars().map(|c| item(&c.to_string())).collect()
    }

    fn queue(names: &str) -> PlayQueue {
        let mut queue = PlayQueue::new();
        queue.extend(rows(names));
        queue
    }

    #[test]
    fn windows_merge_literal_path_edits_and_playback_order_in_either_save_order() {
        let row = |name: &str| QueueItem::new(MediaUri::Local(name.into()), "A", Kind::Video);
        for path_first in [false, true] {
            let dir = TestDir::new("queue-merge-literal");
            let file = dir.join("queue.json");
            let mut a = QueueStore::load_from(&file);
            let mut base = PlayQueue::new();
            base.extend([row("clips/a.mp4"), item("B")]);
            a.sync_from_queue(&base).unwrap();
            let mut b = QueueStore::load_from(&file);
            let mut rename = b.to_play_queue();
            let expected = row("clips/./a.mp4");
            assert!(rename.replace_occurrence(&expected));
            base.set_order(QueueOrder::RepeatAll);
            let (first, second) = if path_first {
                ((&mut b, &rename), (&mut a, &base))
            } else {
                ((&mut a, &base), (&mut b, &rename))
            };
            assert_eq!(first.0.sync_from_queue(first.1), Ok(true));
            assert_eq!(second.0.sync_from_queue(second.1), Ok(true));
            let saved = QueueStore::load_from(&file);
            assert_eq!(saved.order(), QueueOrder::RepeatAll);
            assert_eq!(
                saved.items()[0].uri.as_local_path().unwrap().as_os_str(),
                "clips/./a.mp4"
            );
            // An independent append must keep the other window's path spelling.
            base.push(item("C"));
            a.sync_from_queue(&base).unwrap();
            let saved = QueueStore::load_from(&file);
            assert_eq!(
                saved.items()[0].uri.as_local_path().unwrap().as_os_str(),
                "clips/./a.mp4"
            );
            assert_eq!(saved.items()[2], item("C"));
        }
    }

    #[test]
    fn incremental_saves_match_whole_queue_serialization_after_edits_and_failures() {
        let dir = TestDir::new("queue-encoded-edits");
        let path = dir.join("queue.json");
        let mut store = QueueStore::load_from(&path);
        let mut q = queue("ABCDE");
        let mut local = QueueItem::new(
            MediaUri::Local("clips/a.mp4".into()),
            "电影 \"A\" \\ %",
            Kind::Video,
        );
        q.push(local.clone());
        q.push(QueueItem::new(
            MediaUri::archive("录像.zip", "1.jpg"),
            "图",
            Kind::Photo,
        ));
        let save = |store: &mut QueueStore, q: &PlayQueue| {
            let expected = crate::bounded_json::encode(
                &super::PersistedQueue {
                    version: super::QUEUE_SCHEMA_VERSION,
                    order: q.order(),
                    items: q.items(),
                },
                MAX_QUEUE_BYTES,
            )
            .unwrap();
            assert_eq!(store.sync_from_queue(q), Ok(true));
            assert_eq!(std::fs::read(&path).unwrap(), expected);
            assert_eq!(QueueStore::load_from(&path).items(), q.items());
        };
        save(&mut store, &q);
        local.uri = MediaUri::Local("clips/./a.mp4".into());
        assert!(q.replace_occurrence(&local));
        save(&mut store, &q);
        for (from, to) in [(0, 6), (6, 0), (3, 4)] {
            assert!(q.move_item(from, to));
            save(&mut store, &q);
        }
        local.title.push('乙');
        local.kind = Kind::Audio;
        assert!(q.replace_occurrence(&local));
        q.set_order(QueueOrder::RepeatAll);
        save(&mut store, &q);
        let before = std::fs::read(&path).unwrap();
        q.remove_indices(&[0, 2, 3]);
        assert_eq!(
            store.sync_items(q.items().to_vec(), q.order(), false, |_, _, _| Err(
                QueueStoreError::Io
            )),
            Err(QueueStoreError::Io)
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        q.set_order(QueueOrder::Shuffle);
        save(&mut store, &q);
        q.clear();
        save(&mut store, &q);
    }

    #[test]
    fn nul_path_replacement_cannot_poison_a_valid_restart_file() {
        let dir = TestDir::new("queue-nul-path");
        let path = dir.join("queue.json");
        let mut store = QueueStore::load_from(&path);
        store.sync_from_queue(&queue("A")).unwrap();
        let before = std::fs::read(&path).unwrap();
        for uri in [
            MediaUri::archive(dir.join("a\0b.zip"), "clip.mp4"),
            MediaUri::Local(dir.join("a\0b.mp4")),
        ] {
            let mut edit = queue("A");
            edit.push(QueueItem::new(uri, "Invalid", Kind::Video));
            let result = store.sync_replacement(&edit, false);
            assert!(!QueueStore::load_from(&path).is_write_blocked());
            assert_eq!(result, Err(QueueStoreError::InvalidSchema));
            assert_eq!(store.sync_from_queue(&edit), Ok(false));
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
    }

    #[test]
    fn relative_filenames_with_literal_percent_roundtrip_without_blocking_the_queue() {
        let dir = TestDir::new("queue-literal-percent");
        let path = dir.join("queue.json");
        let mut store = QueueStore::load_from(&path);
        let mut queue = PlayQueue::new();
        for name in [
            "intro.mp4",
            "clips/100%.mp4",
            "./100% sample.mp4",
            "bad%ZZ.mp4",
            "literal%20.mp4",
        ] {
            queue.push(QueueItem::new(
                MediaUri::Local(name.into()),
                name,
                Kind::Video,
            ));
        }
        assert_eq!(store.sync_from_queue(&queue), Ok(true));
        crate::store::validate_queue_json_bytes(&std::fs::read(&path).unwrap()).unwrap();
        let reopened = QueueStore::load_from(&path);
        assert!(!reopened.is_write_blocked());
        assert_eq!(reopened.items(), queue.items());
    }

    #[test]
    fn decoded_rows_keep_the_first_identity_and_validate_even_discarded_duplicates() {
        let mut data = serde_json::json!({"version": 1, "order": "sequential", "items": [
            {"uri":"a.mp4","title":"First","kind":"video"},
            {"uri":"b.mp4","title":"Second","kind":"video"},
            {"uri":"a.mp4","title":"Other","kind":"audio"}
        ]});
        let dir = TestDir::new("queue-duplicates");
        let path = dir.join("queue.json");
        std::fs::write(&path, data.to_string()).unwrap();
        let (baseline, queue, synced) = QueueStore::restore_from(&path);
        assert!(synced);
        let items = queue.items();
        assert_eq!(baseline.items(), items);
        assert_eq!(QueueStore::load_from(&path).items(), items);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "First");
        assert_eq!(items[0].kind, Kind::Video);
        assert_eq!(items[1].title, "Second");
        data["items"][2]["title"] = "bad\nrow".into();
        assert!(super::validate_persisted_bytes(data.to_string().as_bytes()).is_err());
        std::fs::write(&path, data.to_string()).unwrap();
        let (mut blocked, empty, synced) = QueueStore::restore_from(&path);
        assert!(!synced && blocked.is_write_blocked() && empty.is_empty());
        assert_eq!(
            blocked.sync_from_queue(&queue),
            Err(QueueStoreError::WriteBlocked)
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), data.to_string());
    }

    #[test]
    fn roundtrips_mixed_items_order_and_excludes_session_only_tokenized_urls() {
        let dir = TestDir::new("queue-store-roundtrip");
        let path = dir.join("queue.json");

        let mut store = QueueStore::load_from(&path);
        assert!(!store.is_write_blocked());
        assert!(store.items().is_empty());

        let mut q = store.to_play_queue();
        // Unchanged empty queue does not touch disk.
        assert_eq!(store.sync_from_queue(&q), Ok(false));
        assert!(!path.exists());

        let local_uri = MediaUri::Local(PathBuf::from("/media/ep01.mkv"));
        let public_http = MediaUri::HttpUrl("https://cdn.example.com/ep02.mp4".into());
        let secret_http =
            MediaUri::HttpUrl("https://cdn.example.com/private.m3u8?token=supersecret".into());
        let plugin_uri = MediaUri::Plugin {
            plugin_id: "iris.webdav".into(),
            source_id: "nas".into(),
            entry_id: "/Movies/ep03.mkv".into(),
        };

        q.push(QueueItem::new(local_uri.clone(), "EP 01", Kind::Video));
        q.push(QueueItem::new(public_http.clone(), "EP 02", Kind::Video));
        q.push(QueueItem::new(secret_http, "Secret Stream", Kind::Video));
        q.push(QueueItem::new(plugin_uri.clone(), "EP 03", Kind::Audio));
        q.set_order(QueueOrder::RepeatAll);

        assert_eq!(store.sync_from_queue(&q), Ok(true));
        assert_eq!(store.sync_from_queue(&q), Ok(false));

        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("supersecret"));

        let reloaded = QueueStore::load_from(&path);
        assert!(!reloaded.is_write_blocked());
        let restored = reloaded.to_play_queue();
        assert_eq!(restored.order(), QueueOrder::RepeatAll);
        assert_eq!(restored.len(), 3);
        assert_eq!(restored.get(0).map(|i| &i.uri), Some(&local_uri));
        assert_eq!(restored.get(1).map(|i| &i.uri), Some(&public_http));
        assert_eq!(restored.get(2).map(|i| &i.uri), Some(&plugin_uri));
        assert_eq!(restored.get(2).map(|i| i.kind), Some(Kind::Audio));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_queue_file_is_rejected_without_following_target() {
        let dir = TestDir::new("queue-store-symlink");
        let target = dir.join("target.json");
        let path = dir.join("queue.json");
        let mut target_store = QueueStore::load_from(&target);
        let mut queue = PlayQueue::new();
        queue.push(item("episode"));
        target_store.sync_from_queue(&queue).unwrap();
        let before = std::fs::read(&target).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();

        let store = QueueStore::load_from(&path);
        assert!(store.is_write_blocked());
        assert_eq!(std::fs::read(&target).unwrap(), before);
    }

    #[test]
    fn sibling_edits_preserve_additions_deletions_and_order_and_recheck_corruption() {
        let dir = TestDir::new("queue-windows");
        let path = dir.join("queue.json");
        let mut first = QueueStore::load_from(&path);
        let mut a = PlayQueue::new();
        a.push(item("old"));
        first.sync_from_queue(&a).unwrap();
        let mut second = QueueStore::load_from(&path);
        let mut b = second.to_play_queue();
        a.clear();
        a.push(item("a"));
        a.set_order(QueueOrder::RepeatAll);
        first.sync_from_queue(&a).unwrap();
        b.push(item("b"));
        second.sync_from_queue(&b).unwrap();
        let saved = QueueStore::load_from(&path);
        assert_eq!(saved.items(), &[item("a"), item("b")]);
        assert_eq!(saved.order(), QueueOrder::RepeatAll);
        a.push(item("c"));
        first.sync_from_queue(&a).unwrap();
        assert_eq!(
            QueueStore::load_from(&path).items(),
            &[item("a"), item("b"), item("c")]
        );
        let mut third = QueueStore::load_from(&path);
        let mut c = third.to_play_queue();
        assert!(c.move_item(2, 0));
        third.sync_from_queue(&c).unwrap();
        b.clear();
        second.sync_from_queue(&b).unwrap();
        assert_eq!(
            QueueStore::load_from(&path).items(),
            &[item("c"), item("a")]
        );
        std::fs::write(&path, b"invalid").unwrap();
        a.clear();
        assert!(first.sync_from_queue(&a).is_err());
        assert!(first.is_write_blocked());
        assert_eq!(std::fs::read(&path).unwrap(), b"invalid");
    }

    #[test]
    fn an_observed_removal_detaches_the_old_window_row_from_later_additions() {
        let dir = TestDir::new("queue-readded");
        let path = dir.join("verify-only.json");
        let mut old = QueueStore::load_from(&path);
        old.sync_from_queue(&queue("AB")).unwrap();
        let mut other = QueueStore::load_from(&path);
        other.sync_from_queue(&queue("B")).unwrap();
        let saved = FileStamp::read(&path).unwrap().unwrap();
        old.sync_replacement(&queue("AB"), false).unwrap();
        assert_eq!(FileStamp::read(&path).unwrap(), Some(saved));
        other.sync_from_queue(&queue("BA")).unwrap();
        old.sync_from_queue(&queue("B")).unwrap();
        assert_eq!(QueueStore::load_from(&path).items(), rows("BA"));

        for intervening_save in [false, true] {
            let path = dir.join(format!("queue-{intervening_save}.json"));
            let mut old = QueueStore::load_from(&path);
            old.sync_from_queue(&queue("AB")).unwrap();
            let mut other = QueueStore::load_from(&path);
            other.sync_from_queue(&queue("B")).unwrap();
            old.sync_from_queue(&queue("ABC")).unwrap();
            assert_eq!(QueueStore::load_from(&path).items(), rows("BC"));
            other.sync_from_queue(&queue("BA")).unwrap();
            assert_eq!(QueueStore::load_from(&path).items(), rows("BCA"));
            if intervening_save {
                // Even an unrelated edit that brings the snapshots into the same
                // order cannot give the old occurrence ownership of the new one.
                old.sync_from_queue(&queue("BCA")).unwrap();
            }
            old.sync_from_queue(&queue("BC")).unwrap();
            assert_eq!(QueueStore::load_from(&path).items(), rows("BCA"));
            assert_eq!(old.items(), rows("BC"));
        }
    }

    fn retry_after_observed_removal(failure: QueueStoreError) {
        let dir = TestDir::new("queue-retry-removed");
        let path = dir.join("queue.json");
        let mut old = QueueStore::load_from(&path);
        old.sync_from_queue(&queue("AB")).unwrap();
        let mut sibling = QueueStore::load_from(&path);
        let mut saved = item("B");
        saved.title = "Sibling title".into();
        let mut other = PlayQueue::new();
        other.push(saved.clone());
        if failure == QueueStoreError::QuotaExceeded {
            other.extend((1..MAX_QUEUE_ITEMS).map(|i| {
                QueueItem::new(MediaUri::Local(format!("{i}.mp4").into()), "F", Kind::Video)
            }));
        }
        sibling.sync_from_queue(&other).unwrap();
        let original = std::fs::read(&path).unwrap();

        let mut edit = queue("ABC");
        let mut local = item("B");
        local.title = "Uncommitted title".into();
        assert!(edit.replace_occurrence(&local));
        edit.set_order(QueueOrder::RepeatAll);
        let result = if failure == QueueStoreError::Io {
            // Fail only the final publication, after reading and merging the locked snapshot.
            old.sync_items(edit.items().to_vec(), edit.order(), false, |_, bytes, _| {
                let written = super::decode_queue(bytes).unwrap();
                assert_eq!(written.items, [saved.clone(), item("C")]);
                assert_eq!(written.order, edit.order());
                Err(QueueStoreError::Io)
            })
        } else {
            old.sync_from_queue(&edit)
        };
        assert_eq!(result, Err(failure));
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(old.items(), rows("AB"));
        assert_eq!(old.order(), QueueOrder::default());
        assert!(!old.is_write_blocked());

        // The failed attempt saw A disappear. Its old occurrence cannot delete
        // a new A, nor can the pending B edit acquire ownership of a sibling's title.
        let mut new_a = item("A");
        new_a.title = "Re-added".into();
        other.clear();
        other.extend([saved.clone(), new_a.clone()]);
        sibling.sync_from_queue(&other).unwrap();
        assert!(edit.remove(&item("A").uri));
        assert_eq!(old.sync_from_queue(&edit), Ok(true));
        assert_eq!(old.items(), edit.items());
        let reopened = QueueStore::load_from(&path);
        assert_eq!(reopened.items(), &[saved, new_a, item("C")]);
        assert_eq!(reopened.order(), edit.order());
    }

    #[test]
    fn queue_retry_after_merge_quota_preserves_readded_rows() {
        retry_after_observed_removal(QueueStoreError::QuotaExceeded);
    }

    #[test]
    fn queue_retry_after_publish_failure_preserves_readded_rows() {
        retry_after_observed_removal(QueueStoreError::Io);
    }

    #[test]
    fn sibling_append_and_same_uri_replacement_survive_both_save_orders() {
        let dir = TestDir::new("queue-merge-replacement");
        for append_first in [false, true] {
            let path = dir.join(format!("queue-{append_first}.json"));
            let uri = MediaUri::Plugin {
                plugin_id: "provider".into(),
                source_id: "album".into(),
                entry_id: "song".into(),
            };
            let mut first = QueueStore::load_from(&path);
            let mut queue = PlayQueue::new();
            queue.push(QueueItem::new(uri.clone(), "Old", Kind::Video));
            first.sync_from_queue(&queue).unwrap();
            let mut second = QueueStore::load_from(&path);
            let mut sibling = second.to_play_queue();
            let added = QueueItem::new(
                MediaUri::HttpUrl("https://example.com/other.mp4".into()),
                "Other",
                Kind::Video,
            );
            sibling.push(added.clone());
            let updated = QueueItem::new(uri, "Song", Kind::Audio);
            queue.clear();
            queue.push(updated.clone());

            if append_first {
                second.sync_from_queue(&sibling).unwrap();
                first.sync_replacement(&queue, false).unwrap();
            } else {
                first.sync_replacement(&queue, false).unwrap();
                second.sync_from_queue(&sibling).unwrap();
            }
            assert_eq!(QueueStore::load_from(&path).items(), &[updated, added]);
        }
    }

    #[test]
    fn replacement_after_a_merge_compares_against_the_last_saved_title_and_kind() {
        let dir = TestDir::new("queue-replace-after-merge");
        let path = dir.join("queue.json");
        let queue = |title: &str, kind| {
            let mut queue = PlayQueue::new();
            queue.push(QueueItem::new(
                MediaUri::HttpUrl("https://example.com/stream".into()),
                title,
                kind,
            ));
            queue
        };
        let mut first = QueueStore::load_from(&path);
        let mut local = queue("Old", Kind::Video);
        first.sync_from_queue(&local).unwrap();
        let mut second = QueueStore::load_from(&path);
        let sibling = queue("Song", Kind::Audio);
        first.sync_replacement(&sibling, false).unwrap();

        local.set_order(QueueOrder::RepeatAll);
        second.sync_from_queue(&local).unwrap();
        assert_eq!(QueueStore::load_from(&path).items(), sibling.items());
        assert_eq!(second.items(), local.items());

        let mut updated = queue("Clip", Kind::Video);
        updated.set_order(local.order());
        second.sync_replacement(&updated, false).unwrap();
        assert_eq!(QueueStore::load_from(&path).items(), updated.items());

        // A genuinely concurrent replacement still keeps the first saved copy.
        first
            .sync_replacement(&queue("Other", Kind::Audio), false)
            .unwrap();
        assert_eq!(QueueStore::load_from(&path).items(), updated.items());

        // Verification alone must not normalize a sibling's on-disk title
        // in the comparison baseline before the next explicit replacement.
        let raw = std::fs::read_to_string(&path)
            .unwrap()
            .replace("Clip", "新　标题");
        std::fs::write(&path, &raw).unwrap();
        second.sync_replacement(&updated, false).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        second.sync_replacement(&sibling, false).unwrap();
        assert_eq!(QueueStore::load_from(&path).items(), sibling.items());
    }

    #[test]
    fn sibling_merge_bounds_derived_titles_and_rejects_oversized_encoded_uris() {
        let dir = TestDir::new("queue-store-merge-limits");
        let path = dir.join("queue.json");
        let snapshot = |uri: String| {
            serde_json::json!({
                "version": 1, "order": "sequential",
                "items": [{"uri": uri, "title": "", "kind": "video"}]
            })
            .to_string()
        };
        let mut store = QueueStore::load_from(&path);
        let mut queue = store.to_play_queue();
        queue.push(item("local"));

        let oversized = snapshot(format!("iris-plugin://plugin/source/{}", "影".repeat(1000)));
        std::fs::write(&path, &oversized).unwrap();
        assert_eq!(QueueStore::load_from(&path).items().len(), 1);
        assert_eq!(
            store.sync_from_queue(&queue),
            Err(QueueStoreError::QuotaExceeded)
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), oversized);
        assert!(store.items().is_empty());
        assert!(!store.is_write_blocked());

        let name = "a".repeat(super::MAX_TITLE_BYTES);
        let url = format!("https://example.com/{name}.mp4");
        std::fs::write(&path, snapshot(url.clone())).unwrap();
        assert_eq!(store.sync_from_queue(&queue), Ok(true));
        let restored = QueueStore::load_from(&path);
        assert!(!restored.is_write_blocked());
        assert_eq!(restored.items().len(), 2);
        assert_eq!(
            restored.items()[0],
            QueueItem::new(MediaUri::HttpUrl(url), name, Kind::Video)
        );
        assert_eq!(restored.items()[1], queue.items()[0]);
    }

    #[test]
    fn queue_roundtrips_multiple_batches_and_long_encoded_local_paths() {
        let dir = TestDir::new("queue-store-batches");
        let path = dir.join("queue.json");
        let mut store = QueueStore::load_from(&path);
        let mut q = PlayQueue::new();
        let prefix = "测试目录".repeat(17);
        let item = |i| {
            let name = format!("{prefix}-{i}");
            QueueItem::new(
                MediaUri::Local(dir.join(format!("{name}.mp4"))),
                name,
                Kind::Video,
            )
        };
        assert_eq!(q.extend((0..1500).map(item)), 1500);
        assert_eq!(store.sync_from_queue(&q), Ok(true));
        assert!(std::fs::metadata(&path).unwrap().len() > 1024 * 1024);
        assert_eq!(q.extend((1500..2001).map(item)), 501);
        assert_eq!(store.sync_from_queue(&q), Ok(true));
        assert_eq!(QueueStore::load_from(&path).items(), q.items());
    }

    #[test]
    fn escaped_local_paths_obey_the_encoded_byte_limit_without_losing_the_snapshot() {
        let dir = TestDir::new("queue-encoded-path-limit");
        let path = dir.join("queue.json");
        let mut store = QueueStore::load_from(&path);
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let available = super::MAX_URI_BYTES - MediaUri::Local(root.into()).to_uri_string().len();
        let exact = format!(
            "{root}{}{}",
            "#".repeat(available / 3),
            "a".repeat(available % 3)
        );
        let queue = |name: &str| {
            let mut q = PlayQueue::new();
            q.push(QueueItem::new(
                MediaUri::Local(name.into()),
                "第 1 集",
                Kind::Video,
            ));
            q
        };
        let q = queue(&exact);
        assert_eq!(q.items()[0].uri.to_uri_string().len(), super::MAX_URI_BYTES);
        assert_eq!(store.sync_from_queue(&q), Ok(true));
        let original = std::fs::read(&path).unwrap();
        assert_eq!(
            store.sync_from_queue(&queue(&format!("{exact}a"))),
            Err(QueueStoreError::QuotaExceeded)
        );
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(QueueStore::load_from(&path).items(), q.items());
    }

    #[test]
    fn oversized_edits_never_replace_the_snapshot_or_advance_the_baseline() {
        let dir = TestDir::new("queue-store-save-quota");
        let path = dir.join("queue.json");
        let mut store = QueueStore::load_from(&path);
        let mut q = PlayQueue::new();
        q.push(item("original"));
        store.sync_from_queue(&q).unwrap();
        let original = std::fs::read(&path).unwrap();
        for (count, prefix) in [
            (MAX_QUEUE_ITEMS + 1, String::new()),
            (1200, "a".repeat(7200)),
        ] {
            q.clear();
            q.extend((0..count).map(|i| item(&format!("{prefix}{i}"))));
            assert_eq!(
                store.sync_from_queue(&q),
                Err(QueueStoreError::QuotaExceeded)
            );
            assert_eq!(
                store.save_to(&path, &q),
                Err(QueueStoreError::QuotaExceeded)
            );
            assert_eq!(std::fs::read(&path).unwrap(), original);
            assert_eq!(store.items(), &[item("original")]);
            assert!(!store.is_write_blocked());
        }
        q.clear();
        q.push(item("recovered"));
        assert_eq!(store.sync_from_queue(&q), Ok(true));
        assert_eq!(QueueStore::load_from(&path).items(), q.items());
    }

    #[test]
    fn direct_save_to_preserves_a_corrupt_existing_snapshot() {
        let dir = TestDir::new("queue-store-direct-save-fail-closed");
        let path = dir.join("queue.json");
        let corrupt = br#"{"version":1,"items":[}"#;
        std::fs::write(&path, corrupt).unwrap();

        // This store was loaded from a different, clean path. Its local state
        // therefore cannot tell save_to that the destination is unreadable.
        let store = QueueStore::load_from(&dir.join("other.json"));
        let mut queue = PlayQueue::new();
        queue.push(item("episode"));

        assert_eq!(
            store.save_to(&path, &queue),
            Err(QueueStoreError::WriteBlocked)
        );
        assert_eq!(std::fs::read(&path).unwrap(), corrupt);
    }

    #[test]
    fn independent_play_next_edits_survive_both_save_orders() {
        let dir = TestDir::new("queue-play-next");
        for reverse in [false, true] {
            let path = dir.join(format!("queue-{reverse}.json"));
            let mut first = QueueStore::load_from(&path);
            let mut a = queue("ABCD");
            first.sync_from_queue(&a).unwrap();
            let mut second = QueueStore::load_from(&path);
            let mut b = second.to_play_queue();
            a.insert_next(Some(&item("A").uri), item("X"));
            b.insert_next(Some(&item("C").uri), item("Y"));
            let mut saves = [(&mut first, &a), (&mut second, &b)];
            if reverse {
                saves.reverse();
            }
            for (store, queue) in saves {
                assert_eq!(store.sync_from_queue(queue), Ok(true));
            }
            assert_eq!(QueueStore::load_from(&path).items(), rows("AXBCYD"));
        }
    }

    #[test]
    fn shared_data_outcomes_keep_independent_queue_edits_through_restart() {
        let dir = TestDir::new("queue-interleavings");
        // Each window edits a disjoint run. These are its successive visible
        // rows, independent of how the two histories are interleaved on disk.
        let renamed = QueueItem::new(item("B").uri, "E", Kind::Audio);
        let left = [
            rows("ABC"),
            rows("CAB"),
            vec![item("C"), item("A"), renamed.clone()],
        ];
        let right = [rows("DEF"), rows("EFD"), rows("ED")];

        // A set bit is a save by the right window. Choose its two turns.
        for turns in (0u8..16).filter(|bits| bits.count_ones() == 2) {
            let path = dir.join(format!("{turns}.json"));
            let mut initial = queue("ABCDEF");
            initial.set_order(QueueOrder::RepeatAll);
            QueueStore::load_from(&path)
                .sync_from_queue(&initial)
                .unwrap();
            let open = || {
                let store = QueueStore::load_from(&path);
                let live = store.to_play_queue();
                (store, live)
            };
            let mut windows = [open(), open()];
            let mut done = [0; 2];
            for step in 0..4 {
                let writer = usize::from((turns >> step) & 1);
                let (store, live) = &mut windows[writer];
                assert!(match (writer, done[writer]) {
                    (0, 0) => live.move_item(2, 0),
                    (0, 1) => live.replace_occurrence(&renamed),
                    (1, 0) => live.move_item(3, 5),
                    (1, 1) => live.remove(&item("F").uri),
                    _ => unreachable!(),
                });
                done[writer] += 1;
                let expected = [left[done[0]].as_slice(), right[done[1]].as_slice()].concat();
                assert_eq!(store.sync_from_queue(live), Ok(true));
                let saved = QueueStore::load_from(&path);
                assert!(!saved.is_write_blocked());
                assert_eq!(saved.items(), expected, "turns {turns:04b}, step {step}");
                assert_eq!(saved.order(), QueueOrder::RepeatAll);
            }

            // B and E now display the same title. Delete E by identity, then
            // append a fresh occurrence of the previously deleted F.
            let mut reopened = QueueStore::load_from(&path);
            let mut next = reopened.to_play_queue();
            assert!(next.remove(&item("E").uri));
            assert!(next.push(item("F")));
            assert_eq!(reopened.sync_from_queue(&next), Ok(true));
            let saved = QueueStore::load_from(&path);
            assert_eq!(saved.items(), [left[2].as_slice(), &rows("DF")].concat());
            assert_eq!(saved.order(), QueueOrder::RepeatAll);
        }
    }

    #[test]
    fn shared_data_outcomes_detect_lost_appends_and_block_truncated_queues() {
        let dir = TestDir::new("queue-interrupted-saves");
        let path = dir.join("queue.json");
        let mut first = QueueStore::load_from(&path);
        first.sync_from_queue(&queue("AB")).unwrap();
        let mut second = QueueStore::load_from(&path);
        let mut a = first.to_play_queue();
        let mut b = second.to_play_queue();
        assert!(a.push(item("X")));
        assert!(b.push(item("Y")));
        assert_eq!(first.sync_from_queue(&a), Ok(true));
        assert_eq!(QueueStore::load_from(&path).items(), rows("ABX"));
        assert_eq!(second.sync_from_queue(&b), Ok(true));

        // Two appends target the same gap. Both must survive, in either order.
        let complete = |items: &[QueueItem]| items == rows("ABXY") || items == rows("ABYX");
        assert!(complete(QueueStore::load_from(&path).items()));
        let valid = std::fs::read(&path).unwrap();

        // Negative control: a stale full replacement is readable but loses Y.
        first.save_to(&path, &a).unwrap();
        let stale = QueueStore::load_from(&path);
        assert!(!stale.is_write_blocked());
        assert_eq!(stale.items(), rows("ABX"));
        assert!(!complete(stale.items()));

        let partial = &valid[..valid.len() / 2];
        std::fs::write(&path, partial).unwrap();
        assert!(QueueStore::load_from(&path).is_write_blocked());
        for (store, draft) in [(&mut first, &mut a), (&mut second, &mut b)] {
            assert!(draft.push(item("Z")));
            let error = store.sync_from_queue(draft).unwrap_err();
            assert_eq!(error, QueueStoreError::InvalidSchema);
            assert!(store.is_write_blocked());
            assert_eq!(std::fs::read(&path).unwrap(), partial);
        }

        // Repair does not authorize either stale writer. Reopen to edit again.
        std::fs::write(&path, &valid).unwrap();
        for (store, draft) in [(&mut first, &a), (&mut second, &b)] {
            let error = store.sync_from_queue(draft).unwrap_err();
            assert_eq!(error, QueueStoreError::WriteBlocked);
            assert_eq!(std::fs::read(&path).unwrap(), valid);
        }
        let mut reopened = QueueStore::load_from(&path);
        let mut next = reopened.to_play_queue();
        assert!(next.push(item("Z")));
        assert_eq!(reopened.sync_from_queue(&next), Ok(true));
        let saved = QueueStore::load_from(&path);
        let (last, previous) = saved.items().split_last().unwrap();
        assert_eq!(last, &item("Z"));
        assert!(complete(previous));
    }

    #[test]
    fn window_edits_combine_independent_moves_insertions_and_deletions_by_uri() {
        for (a, b, expected) in [
            ("BACD", "ABDC", "BADC"),
            ("XABCD", "ABCDY", "XABCDY"),
            ("AXBCD", "AXBCD", "AXBCD"),
            ("AXBCD", "ACD", "AXCD"),
            ("ABXCD", "ACD", "AXCD"),
            ("BACD", "ABCYD", "BACYD"),
            ("BAXCD", "ABDC", "BAXDC"),
            ("ACD", "BACD", "ACD"),
            ("ABXYCD", "ABCZD", "ABXYCZD"),
        ] {
            for (local, disk) in [(a, b), (b, a)] {
                assert_eq!(
                    super::merge_window_edits(
                        &rows("ABCD"),
                        &rows(local),
                        rows(disk),
                        &mut super::DiskBaseline::Local(None)
                    )
                    .unwrap()
                    .0,
                    rows(expected),
                    "local {local}, disk {disk}"
                );
            }
        }
        // Both windows added the same URI at different positions. The saved copy wins.
        let mut edited = rows("ABCXD");
        edited[3].title = "different title".into();
        assert_eq!(
            super::merge_window_edits(
                &rows("ABCD"),
                &edited,
                rows("AXBCD"),
                &mut super::DiskBaseline::Local(None)
            )
            .unwrap()
            .0,
            rows("AXBCD")
        );
    }

    #[test]
    fn corrupt_unknown_field_duplicate_key_and_oversize_files_block_writes_fail_closed() {
        let dir = TestDir::new("queue-store-fail-closed");
        let path = dir.join("queue.json");

        let mut candidate = PlayQueue::new();
        candidate.push(QueueItem::new(
            MediaUri::Local(PathBuf::from("/media/new.mp4")),
            "Should Not Clobber",
            Kind::Video,
        ));

        let invalid_payloads: Vec<(&str, Vec<u8>)> = vec![
            ("corrupt-json", b"{ broken queue json".to_vec()),
            (
                "unknown-root-field",
                br#"{"version":1,"order":"sequential","items":[],"extra":true}"#.to_vec(),
            ),
            (
                "unknown-item-field",
                br#"{"version":1,"order":"sequential","items":[{"uri":"/a.mp4","title":"A","kind":"video","evil":1}]}"#.to_vec(),
            ),
            (
                "duplicate-key",
                br#"{"version":1,"version":1,"order":"sequential","items":[]}"#.to_vec(),
            ),
            (
                "future-version",
                br#"{"version":99,"order":"sequential","items":[]}"#.to_vec(),
            ),
            (
                "ssrf-url",
                br#"{"version":1,"order":"sequential","items":[{"uri":"http://169.254.169.254/a.mp4","title":"Meta","kind":"video"}]}"#.to_vec(),
            ),
            (
                "plugin-bidi-uri",
                br#"{"version":1,"order":"sequential","items":[{"uri":"iris-plugin://plugin/source/%E2%80%AEentry","title":"Bidi","kind":"video"}]}"#.to_vec(),
            ),
            (
                "malformed-file-escape",
                br#"{"version":1,"order":"sequential","items":[{"uri":"FiLe:///clips/bad%ZZ.mp4","title":"BadEscape","kind":"video"}]}"#.to_vec(),
            ),
            (
                "malformed-percent-escape",
                br#"{"version":1,"order":"sequential","items":[{"uri":"iris-plugin://plugin/source/bad%ZZentry","title":"BadEscape","kind":"video"}]}"#.to_vec(),
            ),
            (
                "truncated-percent-escape",
                br#"{"version":1,"order":"sequential","items":[{"uri":"iris-local:clip%2","title":"TruncEscape","kind":"video"}]}"#.to_vec(),
            ),
            ("oversize", vec![b' '; MAX_QUEUE_BYTES + 1]),
        ];

        for (label, bytes) in invalid_payloads {
            std::fs::write(&path, &bytes).unwrap();
            let mut store = QueueStore::load_from(&path);
            assert!(
                store.is_write_blocked(),
                "expected write_blocked for {label}"
            );
            assert!(store.items().is_empty(), "{label}");
            assert_eq!(
                store.sync_from_queue(&candidate),
                Err(QueueStoreError::WriteBlocked),
                "{label}"
            );
            assert_eq!(
                std::fs::read(&path).unwrap(),
                bytes,
                "corrupt file must stay untouched on disk for {label}"
            );
        }

        // > MAX_QUEUE_ITEMS must also fail closed without clobbering.
        let mut items = Vec::with_capacity(MAX_QUEUE_ITEMS + 1);
        for i in 0..=MAX_QUEUE_ITEMS {
            items.push(serde_json::json!({
                "uri": format!("/m/{i}.mp4"),
                "title": format!("T{i}"),
                "kind": "video"
            }));
        }
        let too_many = serde_json::json!({
            "version": 1,
            "order": "sequential",
            "items": items
        })
        .to_string();
        std::fs::write(&path, &too_many).unwrap();
        let mut store = QueueStore::load_from(&path);
        assert!(store.is_write_blocked());
        assert_eq!(
            store.sync_from_queue(&candidate),
            Err(QueueStoreError::WriteBlocked)
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), too_many);

        let unsafe_uri = MediaUri::Plugin {
            plugin_id: "plugin".into(),
            source_id: "source".into(),
            entry_id: "entry\u{202e}".into(),
        };
        let unsafe_item = QueueItem::new(unsafe_uri, "unsafe", Kind::Video);
        assert!(
            super::filter_persistable_items(std::iter::once(&unsafe_item))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn unchanged_disk_tracks_version_and_still_detects_empty_or_late_corrupt_files() {
        let dir = TestDir::new("queue-store-version-fastpath");
        let path = dir.join("queue.json");
        // An empty file appearing before first save is invalid, not absent.
        let mut empty_guard = QueueStore::load_from(&path);
        std::fs::write(&path, b"").unwrap();
        let mut q0 = PlayQueue::new();
        q0.push(item("a"));
        assert!(empty_guard.sync_from_queue(&q0).is_err());
        assert!(empty_guard.is_write_blocked());
        assert_eq!(
            empty_guard.sync_from_queue(&PlayQueue::new()),
            Err(QueueStoreError::WriteBlocked)
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"");
        std::fs::remove_file(&path).unwrap();

        // Normal clean saves advance the file version and stay in sync.
        let local_version = |store: &QueueStore| match &store.disk {
            super::DiskBaseline::Local(Some(version)) => *version,
            other => panic!("expected a versioned local queue, got {other:?}"),
        };
        let mut store = QueueStore::load_from(&path);
        let mut q = PlayQueue::new();
        q.push(item("one"));
        assert_eq!(store.sync_from_queue(&q), Ok(true));
        let v1 = local_version(&store);
        store.sync_replacement(&q, false).unwrap();
        assert_eq!(v1, local_version(&QueueStore::load_from(&path)));

        q.push(item("two"));
        assert_eq!(store.sync_from_queue(&q), Ok(true));
        assert_ne!(v1, local_version(&store));
        assert_eq!(QueueStore::load_from(&path).items(), q.items());

        // Late external corruption invalidates FileStamp and fails closed.
        std::fs::write(&path, b"{corrupt").unwrap();
        let mut same = store.clone();
        assert!(same.sync_replacement(&q, false).is_err());
        assert!(same.is_write_blocked());
        q.push(item("three"));
        assert!(store.sync_from_queue(&q).is_err());
        assert!(store.is_write_blocked());
        assert_eq!(std::fs::read(&path).unwrap(), b"{corrupt");
    }

    #[test]
    fn convergent_edits_do_not_republish_and_advance_the_local_baseline() {
        let dir = TestDir::new("queue-convergent");
        let path = dir.join("queue.json");
        let mut a = QueueStore::load_from(&path);
        a.sync_from_queue(&queue("A")).unwrap();
        let mut b = QueueStore::load_from(&path);
        a.sync_from_queue(&queue("AB")).unwrap();
        let saved = FileStamp::read(&path).unwrap().unwrap();
        assert_eq!(b.sync_from_queue(&queue("AB")), Ok(false));
        assert_eq!(b.items(), rows("AB"));
        assert_eq!(FileStamp::read(&path).unwrap(), Some(saved));
        assert!(matches!(b.disk, super::DiskBaseline::Local(Some(ref v)) if *v == saved));
        // B has acquired its own new baseline even when publication was unnecessary.
        assert_eq!(b.sync_from_queue(&queue("A")), Ok(true));
        assert_eq!(QueueStore::load_from(&path).items(), rows("A"));
    }

    #[test]
    fn unchanged_merged_bytes_keep_readded_rows_detached() {
        let dir = TestDir::new("queue-convergent-merged");
        let path = dir.join("queue.json");
        let mut a = QueueStore::load_from(&path);
        a.sync_from_queue(&queue("AB")).unwrap();
        let mut b = QueueStore::load_from(&path);
        b.sync_from_queue(&queue("B")).unwrap();
        a.sync_replacement(&queue("AB"), false).unwrap();
        b.sync_from_queue(&queue("BA")).unwrap();
        let saved = FileStamp::read(&path).unwrap().unwrap();
        assert_eq!(a.sync_from_queue(&queue("BA")), Ok(false));
        assert_eq!(a.items(), rows("BA"));
        assert_eq!(a.sync_from_queue(&queue("B")), Ok(false));
        assert_eq!(a.items(), rows("B"));
        assert_eq!(FileStamp::read(&path).unwrap(), Some(saved));
        assert_eq!(QueueStore::load_from(&path).items(), rows("BA"));
    }

    #[test]
    fn identical_replacement_refreshes_only_a_validated_file_version() {
        let dir = TestDir::new("queue-version-refresh");
        let path = dir.join("queue.json");
        let mut a = QueueStore::load_from(&path);
        a.sync_from_queue(&queue("AB")).unwrap();
        let mut raw = std::fs::read(&path).unwrap();
        raw.push(b' ');
        crate::fs_util::atomic_write(&path, &raw).unwrap();
        let saved = FileStamp::read(&path).unwrap().unwrap();
        a.sync_replacement(&queue("AB"), false).unwrap();
        assert!(matches!(a.disk, super::DiskBaseline::Local(Some(ref v)) if *v == saved));
        assert_eq!(std::fs::read(&path).unwrap(), raw);
        raw[0] = b'!';
        crate::fs_util::atomic_write(&path, &raw).unwrap();
        assert!(a.sync_replacement(&queue("AB"), false).is_err());
        assert!(a.is_write_blocked());
        assert_eq!(std::fs::read(&path).unwrap(), raw);
    }

    #[test]
    fn equality_of_decoded_rows_does_not_suppress_a_canonical_rewrite() {
        let dir = TestDir::new("queue-convergent-raw");
        let path = dir.join("queue.json");
        let mut a = QueueStore::load_from(&path);
        a.sync_from_queue(&queue("A")).unwrap();
        let mut b = QueueStore::load_from(&path);
        a.sync_from_queue(&queue("AB")).unwrap();
        let expected = std::fs::read(&path).unwrap();
        let mut raw = expected.clone();
        raw.push(b' ');
        crate::fs_util::atomic_write(&path, &raw).unwrap();
        assert_eq!(b.sync_from_queue(&queue("AB")), Ok(true));
        assert_eq!(std::fs::read(&path).unwrap(), expected);
    }

    #[test]
    fn merged_write_compares_beyond_the_first_chunk_when_lengths_match() {
        let dir = TestDir::new("queue-compare-tail");
        let path = dir.join("queue.json");
        let mut a = QueueStore::load_from(&path);
        let mut local = PlayQueue::new();
        local.extend((0..500).map(|i| item(&format!("clip-{i}"))));
        a.sync_from_queue(&local).unwrap();
        let mut b = QueueStore::load_from(&path);
        let mut sibling = b.to_play_queue();
        sibling.push(item("extra"));
        b.sync_from_queue(&sibling).unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(local.move_item(499, 498));
        assert_eq!(a.sync_from_queue(&local), Ok(true));
        let after = std::fs::read(&path).unwrap();
        assert_eq!(before.len(), after.len());
        assert_eq!(before[..16 * 1024], after[..16 * 1024]);
        assert!(sibling.move_item(499, 498));
        assert_eq!(QueueStore::load_from(&path).items(), sibling.items());
    }

    #[test]
    fn comparison_rejects_another_replacement_after_the_locked_read() {
        for (loaded, external) in [("", ""), ("A", "A"), ("A", "A "), ("A", "AB"), ("A", "AC")] {
            let dir = TestDir::new("queue-compare-replaced");
            let path = dir.join("queue.json");
            let mut store = QueueStore::load_from(&path);
            store.sync_from_queue(&queue(loaded)).unwrap();
            if external.ends_with(' ') {
                let mut raw = std::fs::read(&path).unwrap();
                raw.push(b' ');
                std::fs::write(&path, raw).unwrap();
            } else if loaded != external {
                QueueStore::load_from(&path)
                    .sync_from_queue(&queue(external))
                    .unwrap();
            }
            let mut corrupt = std::fs::read(&path).unwrap_or_else(|_| vec![0]);
            corrupt[0] = b'!';
            let result = store.sync_items(
                rows("AB"),
                QueueOrder::default(),
                false,
                |path, bytes, version| {
                    // Simulate a non-cooperating writer which ignores queue.lock.
                    crate::fs_util::atomic_write(path, &corrupt).unwrap();
                    super::write_persisted_queue(path, bytes, version)
                },
            );
            assert_eq!(result, Err(QueueStoreError::Io));
            assert_eq!(store.items(), rows(loaded));
            assert!(store.sync_from_queue(&queue("AB")).is_err());
            assert!(store.is_write_blocked());
            assert_eq!(std::fs::read(&path).unwrap(), corrupt);
        }
    }
}
