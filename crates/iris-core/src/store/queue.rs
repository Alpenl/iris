//! Fail-closed persistent playback queue store (`<data_dir>/queue.json`).
//!
//! Uses `bounded_json::decode` + `#[serde(deny_unknown_fields)]` with strict byte and item
//! caps. If an existing `queue.json` cannot be read or fails validation, `write_blocked` is
//! set so subsequent queue mutations never overwrite the corrupt file on disk.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use iris_base::net::http_client::validate_stream_url;
use serde::{Deserialize, Serialize};

use crate::bounded_json::{self, BoundedJsonError};
use crate::catalog::{PlayQueue, QueueItem, QueueOrder};
use crate::fs_util;
use crate::library::Kind;
use crate::media_uri::{MediaUri, has_malformed_percent_escape, starts_with_known_scheme};
use crate::photo::FileVersion;
use crate::playlist::{is_clean_ascii_title, is_forbidden_export_char, sanitize_single_line_title};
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

/// Writes borrow validated queue rows. Reads keep the original URI text until
/// the byte limit and forbidden characters have been checked.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PersistedQueue<T = Vec<PersistedQueueItem>> {
    version: u32,
    order: QueueOrder,
    items: T,
}

type SavedMetadata = HashMap<MediaUri, (String, Kind)>;

/// Live queues stay independent. For a merged snapshot remember only the
/// metadata that differed from this window's rows at its last successful save.
#[derive(Clone, Debug, Default)]
enum DiskBaseline {
    #[default]
    Missing,
    Local(Option<FileVersion>),
    Merged(SavedMetadata),
}

impl DiskBaseline {
    fn row_unchanged(&self, local: &QueueItem, disk: &QueueItem) -> bool {
        if let Self::Merged(rows) = self
            && let Some((title, kind)) = rows.get(&disk.uri)
        {
            return disk.title == *title && disk.kind == *kind;
        }
        disk == local
    }
}

/// Fail-closed persistence handle for [`PlayQueue`] (`queue.json`).
#[derive(Clone, Debug, Default)]
pub struct QueueStore {
    items: Vec<QueueItem>,
    order: QueueOrder,
    backing_path: Option<PathBuf>,
    write_guard: WriteGuard,
    warned_write_blocked: bool,
    disk: DiskBaseline,
}

impl QueueStore {
    pub fn file_path() -> Option<PathBuf> {
        fs_util::data_dir().map(|d| d.join("queue.json"))
    }

    pub fn in_memory() -> Self {
        Self::default()
    }

    pub fn load() -> Self {
        Self::file_path()
            .map(|p| Self::load_from(&p))
            .unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> Self {
        match read_queue_file(path) {
            Ok(Some((items, order, disk_version))) => Self {
                items,
                order,
                backing_path: Some(path.to_path_buf()),
                write_guard: WriteGuard::default(),
                warned_write_blocked: false,
                disk: DiskBaseline::Local(disk_version),
            },
            Ok(None) => Self {
                backing_path: Some(path.to_path_buf()),
                ..Self::default()
            },
            Err(err) => {
                log::warn!(
                    "loading queue from {} failed ({err}); keeping file intact and blocking writes",
                    path.display()
                );
                Self {
                    backing_path: Some(path.to_path_buf()),
                    write_guard: WriteGuard::load_error(),
                    warned_write_blocked: false,
                    ..Self::default()
                }
            }
        }
    }

    pub fn is_write_blocked(&self) -> bool {
        self.write_guard.is_blocked()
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
        if queue.order() == self.order
            && queue.len() == self.items.len()
            && self.items.iter().zip(queue.items()).all(|(saved, live)| {
                saved == live && is_clean_ascii_title(&saved.title, MAX_TITLE_BYTES)
            })
        {
            return Ok(false);
        }
        self.sync_items(filter_persistable_items(queue.items())?, queue.order())
    }

    /// A replacement is all-or-nothing: dropping even one private/invalid identity
    /// would silently turn a successful replacement into a different playlist.
    pub fn sync_replacement(
        &mut self,
        queue: &PlayQueue,
        private: bool,
    ) -> Result<(), QueueStoreError> {
        let items = complete_persistable_items(queue.items())?;
        if !private {
            if self.is_write_blocked() {
                return Err(QueueStoreError::WriteBlocked);
            }
            self.sync_items(items, queue.order())?;
        }
        Ok(())
    }

    fn sync_items(
        &mut self,
        next_items: Vec<QueueItem>,
        next_order: QueueOrder,
    ) -> Result<bool, QueueStoreError> {
        if self.items == next_items && self.order == next_order {
            return Ok(false);
        }
        if self.write_guard.is_blocked() {
            if !self.warned_write_blocked {
                log::warn!("refusing to overwrite unreadable or corrupt queue.json");
                self.warned_write_blocked = true;
            }
            return Err(QueueStoreError::WriteBlocked);
        }
        let Some(path) = self.backing_path.as_deref() else {
            self.items = next_items;
            self.order = next_order;
            return Ok(false);
        };
        // Windows have independent live queues but one restart file. Apply only
        // this window's changes to the latest disk state under the writer lock.
        let _lock =
            fs_util::lock_file(&path.with_extension("lock")).map_err(|_| QueueStoreError::Io)?;
        let disk_unchanged = match &self.disk {
            DiskBaseline::Missing => std::fs::symlink_metadata(path)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
            DiskBaseline::Local(Some(known)) => FileVersion::read_any(path).as_ref() == Some(known),
            _ => false,
        };
        let baseline = if disk_unchanged {
            DiskBaseline::Local(write_persisted_queue(path, &next_items, next_order)?)
        } else {
            let (disk, disk_order) = match read_queue_file(path) {
                Ok(Some((items, order, _))) => (items, order),
                Ok(None) => (Vec::new(), QueueOrder::default()),
                Err(err) => {
                    self.write_guard.mark_load_error();
                    return Err(err);
                }
            };
            let order = if next_order == self.order {
                disk_order
            } else {
                next_order
            };
            if order == next_order
                && disk == self.items
                && !matches!(self.disk, DiskBaseline::Merged(_))
            {
                DiskBaseline::Local(write_persisted_queue(path, &next_items, order)?)
            } else {
                let (merged, differences) =
                    merge_window_edits(&self.items, &next_items, disk, &self.disk)?;
                let version = write_persisted_queue(path, &merged, order)?;
                if merged == next_items && order == next_order {
                    DiskBaseline::Local(version)
                } else {
                    DiskBaseline::Merged(differences)
                }
            }
        };
        // Keep the local baseline. Otherwise the next local edit would look like
        // an explicit deletion of everything added by a sibling.
        self.items = next_items;
        self.order = next_order;
        self.disk = baseline;
        Ok(true)
    }

    /// Explicitly writes `queue` to `path` unless this store is `write_blocked`.
    pub fn save_to(&self, path: &Path, queue: &PlayQueue) -> Result<(), QueueStoreError> {
        if self.write_guard.is_blocked() {
            return Err(QueueStoreError::WriteBlocked);
        }
        let items = filter_persistable_items(queue.items())?;
        // Keep this explicit persistence entry point fail-closed as well.  A
        // caller can pass a path that was never loaded by this store, so the
        // store-local `write_blocked` bit does not protect a corrupt target.
        // Validate the current snapshot while holding the same sibling lock
        // used by `sync_from_queue`, then replace it atomically.  This avoids
        // clobbering an unreadable queue (or a file with an unknown schema)
        // merely because the caller requested a direct save.
        let _lock =
            fs_util::lock_file(&path.with_extension("lock")).map_err(|_| QueueStoreError::Io)?;
        if read_queue_file(path).is_err() {
            return Err(QueueStoreError::WriteBlocked);
        }
        write_persisted_queue(path, &items, queue.order()).map(|_| ())
    }
}

impl super::Store {
    /// Backing data directory associated with this store, when loaded from disk.
    pub fn backing_dir(&self) -> Option<&Path> {
        self.backing_dir.as_deref()
    }
}

type ReadQueueSnapshot = (Vec<QueueItem>, QueueOrder, Option<FileVersion>);

pub(super) fn validate_persisted_bytes(bytes: &[u8]) -> Result<(), String> {
    decode_queue(bytes).map(|_| ()).map_err(|e| e.to_string())
}

fn read_queue_file(path: &Path) -> Result<Option<ReadQueueSnapshot>, QueueStoreError> {
    let Some(file) = fs_util::open_regular_file(path).map_err(|_| QueueStoreError::Io)? else {
        return Ok(None);
    };
    let meta = file.metadata().map_err(|_| QueueStoreError::Io)?;
    if !meta.is_file() {
        return Err(QueueStoreError::Io);
    }
    let version = FileVersion::from_file_any(&file, &meta);
    let bytes = fs_util::read_file_bounded(&file, MAX_QUEUE_BYTES).map_err(|err| {
        if err.kind() == std::io::ErrorKind::InvalidData {
            QueueStoreError::TooLarge
        } else {
            QueueStoreError::Io
        }
    })?;
    let (items, order) = decode_queue(&bytes)?;
    Ok(Some((items, order, version)))
}

fn decode_queue(bytes: &[u8]) -> Result<(Vec<QueueItem>, QueueOrder), QueueStoreError> {
    let persisted: PersistedQueue = bounded_json::decode(bytes, MAX_QUEUE_BYTES)?;
    if persisted.version != QUEUE_SCHEMA_VERSION {
        return Err(QueueStoreError::InvalidSchema);
    }
    if persisted.items.len() > MAX_QUEUE_ITEMS {
        return Err(QueueStoreError::QuotaExceeded);
    }
    let mut items = Vec::with_capacity(persisted.items.len());
    for raw in persisted.items {
        if raw.uri.is_empty()
            || raw.uri.len() > MAX_URI_BYTES
            || raw.title.len() > MAX_TITLE_BYTES
            // The serializer preserves literal '%' in plain relative filenames.
            || (has_malformed_percent_escape(&raw.uri) && starts_with_known_scheme(&raw.uri))
            || has_forbidden_encoded_uri_char(&raw.uri)
            || raw.title.chars().any(is_forbidden_export_char)
        {
            return Err(QueueStoreError::InvalidSchema);
        }
        let uri = MediaUri::parse(&raw.uri);
        if !is_persistable_uri(&uri) {
            return Err(QueueStoreError::InvalidSchema);
        }
        let title = if raw.title.trim().is_empty() {
            uri.display_name()
        } else {
            raw.title
        };
        items.push(QueueItem::new(uri, title, raw.kind));
    }
    crate::catalog::retain_first_by_key(&mut items, |item| &item.uri);
    Ok((items, persisted.order))
}

fn merge_window_edits(
    base: &[QueueItem],
    local: &[QueueItem],
    disk: Vec<QueueItem>,
    baseline: &DiskBaseline,
) -> Result<(Vec<QueueItem>, SavedMetadata), QueueStoreError> {
    let original: HashMap<_, _> = base.iter().map(|item| (&item.uri, item)).collect();
    let present: HashSet<_> = disk.iter().map(|item| &item.uri).collect();
    let selected: HashMap<_, _> = local.iter().map(|item| (&item.uri, item)).collect();
    // Only items surviving in both windows can anchor insertions. A deletion
    // on either side wins, even if the other window moved that item.
    let ranks: HashMap<_, _> = base
        .iter()
        .filter(|item| present.contains(&item.uri) && selected.contains_key(&item.uri))
        .enumerate()
        .map(|(rank, item)| (&item.uri, rank))
        .collect();
    let order = |items: &[QueueItem]| {
        items
            .iter()
            .filter_map(|item| ranks.get(&item.uri).copied())
            .collect::<Vec<_>>()
    };
    let mut merged_order = order(&disk);
    let local_order = order(local);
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

    // Keep each new run immediately after its surviving predecessor. Leading
    // and trailing runs stay at the ends, including appends to an empty queue.
    let mut groups = vec![Vec::new(); ranks.len() + 1];
    let mut tail = Vec::new();
    for (items, is_local) in [(disk.as_slice(), false), (local, true)] {
        let mut group = 0;
        let mut remaining = ranks.len();
        for item in items {
            if let Some(&rank) = ranks.get(&item.uri) {
                remaining -= 1;
                group = rank + 1;
                if !is_local {
                    // Compare each side to its own last save. A sibling's already
                    // merged title must not veto a later, independent replacement.
                    let before = original[&item.uri];
                    let next = selected[&item.uri];
                    let row = if next != before && baseline.row_unchanged(before, item) {
                        next
                    } else {
                        item
                    };
                    groups[group].push(row.clone());
                }
                continue;
            }
            // Keep the first saved copy if both windows added the same URI.
            if original.contains_key(&item.uri) || (is_local && present.contains(&item.uri)) {
                continue;
            }
            if remaining == 0 {
                tail.push(item.clone());
            } else {
                groups[group].push(item.clone());
            }
        }
    }
    let mut merged = std::mem::take(&mut groups[0]);
    for rank in merged_order {
        merged.append(&mut groups[rank + 1]);
    }
    merged.append(&mut tail);
    // Bound derived titles and encoded URIs before tracking the exact values saved.
    let merged = complete_persistable_items(&merged)?;
    let differences = merged
        .iter()
        .filter(|row| selected.get(&row.uri).is_some_and(|local| local != row))
        .map(|row| (row.uri.clone(), (row.title.clone(), row.kind)))
        .collect();
    Ok((merged, differences))
}

fn write_persisted_queue(
    path: &Path,
    items: &[QueueItem],
    order: QueueOrder,
) -> Result<Option<FileVersion>, QueueStoreError> {
    let payload = PersistedQueue {
        version: QUEUE_SCHEMA_VERSION,
        order,
        items,
    };
    let bytes = bounded_json::encode(&payload, MAX_QUEUE_BYTES).map_err(|e| match e {
        BoundedJsonError::QuotaExceeded => QueueStoreError::QuotaExceeded,
        BoundedJsonError::Invalid => QueueStoreError::InvalidSchema,
    })?;
    crate::profile_restore::guard_store_write(path).map_err(|_| QueueStoreError::WriteBlocked)?;
    fs_util::atomic_write(path, &bytes).map_err(|_| QueueStoreError::Io)?;
    Ok(FileVersion::read_any(path))
}

fn complete_persistable_items(items: &[QueueItem]) -> Result<Vec<QueueItem>, QueueStoreError> {
    let persisted = filter_persistable_items(items)?;
    if persisted.len() != items.len() {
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

fn filter_persistable_items(items: &[QueueItem]) -> Result<Vec<QueueItem>, QueueStoreError> {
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
    use super::{MAX_QUEUE_BYTES, MAX_QUEUE_ITEMS, QueueStore, QueueStoreError};
    use crate::catalog::{PlayQueue, QueueItem, QueueOrder};
    use crate::library::Kind;
    use crate::media_uri::MediaUri;
    use crate::test_util::TestDir;
    use std::path::PathBuf;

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
        let (items, _) = super::decode_queue(data.to_string().as_bytes()).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "First");
        assert_eq!(items[0].kind, Kind::Video);
        assert_eq!(items[1].title, "Second");
        data["items"][2]["title"] = "bad\nrow".into();
        assert!(super::validate_persisted_bytes(data.to_string().as_bytes()).is_err());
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
        queue.push(QueueItem::new(
            MediaUri::HttpUrl("https://example.com/episode.mp4".into()),
            "episode",
            Kind::Video,
        ));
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
        let item = |title: &str| {
            QueueItem::new(
                MediaUri::HttpUrl(format!("https://example.com/{title}.mp4")),
                title,
                Kind::Video,
            )
        };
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
        queue.push(QueueItem::new(
            MediaUri::HttpUrl("https://example.com/local.mp4".into()),
            "local",
            Kind::Video,
        ));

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
        let item = |name: String| {
            QueueItem::new(
                MediaUri::HttpUrl(format!("https://example.com/{name}.mp4")),
                name,
                Kind::Video,
            )
        };
        q.push(item("original".into()));
        store.sync_from_queue(&q).unwrap();
        let original = std::fs::read(&path).unwrap();
        for (count, prefix) in [
            (MAX_QUEUE_ITEMS + 1, String::new()),
            (1200, "a".repeat(7200)),
        ] {
            q.clear();
            q.extend((0..count).map(|i| item(format!("{prefix}{i}"))));
            assert_eq!(
                store.sync_from_queue(&q),
                Err(QueueStoreError::QuotaExceeded)
            );
            assert_eq!(
                store.save_to(&path, &q),
                Err(QueueStoreError::QuotaExceeded)
            );
            assert_eq!(std::fs::read(&path).unwrap(), original);
            assert_eq!(store.items(), &[item("original".into())]);
            assert!(!store.is_write_blocked());
        }
        q.clear();
        q.push(item("recovered".into()));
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
        queue.push(QueueItem::new(
            MediaUri::HttpUrl("https://example.com/episode.mp4".into()),
            "episode",
            Kind::Video,
        ));

        assert_eq!(
            store.save_to(&path, &queue),
            Err(QueueStoreError::WriteBlocked)
        );
        assert_eq!(std::fs::read(&path).unwrap(), corrupt);
    }

    #[test]
    fn independent_play_next_edits_survive_both_save_orders() {
        let dir = TestDir::new("queue-play-next");
        let item = |name: char| {
            QueueItem::new(
                MediaUri::HttpUrl(format!("https://example.com/{name}.mp4")),
                name.to_string(),
                Kind::Video,
            )
        };
        for reverse in [false, true] {
            let path = dir.join(format!("queue-{reverse}.json"));
            let mut first = QueueStore::load_from(&path);
            let mut a = PlayQueue::new();
            a.extend("ABCD".chars().map(item));
            first.sync_from_queue(&a).unwrap();
            let mut second = QueueStore::load_from(&path);
            let mut b = second.to_play_queue();
            a.insert_next(Some(&item('A').uri), item('X'));
            b.insert_next(Some(&item('C').uri), item('Y'));
            let mut saves = [(&mut first, &a), (&mut second, &b)];
            if reverse {
                saves.reverse();
            }
            for (store, queue) in saves {
                assert_eq!(store.sync_from_queue(queue), Ok(true));
            }
            assert_eq!(
                QueueStore::load_from(&path).items(),
                "AXBCYD".chars().map(item).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn window_edits_combine_independent_moves_insertions_and_deletions_by_uri() {
        let queue = |names: &str| {
            names
                .chars()
                .map(|name| {
                    QueueItem::new(
                        MediaUri::HttpUrl(format!("https://example.com/{name}.mp4")),
                        name.to_string(),
                        Kind::Video,
                    )
                })
                .collect::<Vec<_>>()
        };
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
                        &queue("ABCD"),
                        &queue(local),
                        queue(disk),
                        &super::DiskBaseline::Local(None)
                    )
                    .unwrap()
                    .0,
                    queue(expected),
                    "local {local}, disk {disk}"
                );
            }
        }
        // Both windows added the same URI at different positions. The saved copy wins.
        let mut edited = queue("ABCXD");
        edited[3].title = "different title".into();
        assert_eq!(
            super::merge_window_edits(
                &queue("ABCD"),
                &edited,
                queue("AXBCD"),
                &super::DiskBaseline::Local(None)
            )
            .unwrap()
            .0,
            queue("AXBCD")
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
            super::filter_persistable_items(&[unsafe_item])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn unchanged_disk_tracks_version_and_still_detects_empty_or_late_corrupt_files() {
        let dir = TestDir::new("queue-store-version-fastpath");
        let path = dir.join("queue.json");
        let item = |name: &str| {
            QueueItem::new(
                MediaUri::HttpUrl(format!("https://example.com/{name}.mp4")),
                name,
                Kind::Video,
            )
        };

        // Start from non-existent file; if a 0-byte file appears before first save,
        // `FileVersion::read_any` returns None but symlink_metadata sees the file, so
        // sync must fall back to read_queue_file and fail closed.
        let mut empty_guard = QueueStore::load_from(&path);
        std::fs::write(&path, b"").unwrap();
        let mut q0 = PlayQueue::new();
        q0.push(item("a"));
        assert!(empty_guard.sync_from_queue(&q0).is_err());
        assert!(empty_guard.is_write_blocked());
        assert_eq!(std::fs::read(&path).unwrap(), b"");
        std::fs::remove_file(&path).unwrap();

        // Normal clean saves advance the file version and stay in sync.
        let local_version = |store: &QueueStore| match &store.disk {
            super::DiskBaseline::Local(Some(version)) => version.clone(),
            other => panic!("expected a versioned local queue, got {other:?}"),
        };
        let mut store = QueueStore::load_from(&path);
        let mut q = PlayQueue::new();
        q.push(item("one"));
        assert_eq!(store.sync_from_queue(&q), Ok(true));
        let v1 = local_version(&store);

        q.push(item("two"));
        assert_eq!(store.sync_from_queue(&q), Ok(true));
        assert_ne!(v1, local_version(&store));
        assert_eq!(QueueStore::load_from(&path).items(), q.items());

        // Late external corruption invalidates FileVersion and fails closed.
        std::fs::write(&path, b"{corrupt").unwrap();
        q.push(item("three"));
        assert!(store.sync_from_queue(&q).is_err());
        assert!(store.is_write_blocked());
        assert_eq!(std::fs::read(&path).unwrap(), b"{corrupt");
    }
}
