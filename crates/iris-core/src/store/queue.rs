//! Fail-closed persistent playback queue store (`<data_dir>/queue.json`).
//!
//! Uses `bounded_json::decode` + `#[serde(deny_unknown_fields)]` with strict byte and item
//! caps. If an existing `queue.json` cannot be read or fails validation, `write_blocked` is
//! set so subsequent queue mutations never overwrite the corrupt file on disk.

use std::collections::HashSet;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};

use iris_base::net::http_client::validate_stream_url;
use serde::{Deserialize, Serialize};

use crate::bounded_json::{self, BoundedJsonError};
use crate::catalog::{PlayQueue, QueueItem, QueueOrder};
use crate::fs_util;
use crate::library::Kind;
use crate::media_uri::MediaUri;

/// Maximum serialized size of `queue.json` (1 MiB).
pub const MAX_QUEUE_BYTES: usize = 1024 * 1024;
/// Maximum persisted items in `queue.json`.
pub const MAX_QUEUE_ITEMS: usize = 2000;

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedQueueItem {
    uri: String,
    title: String,
    kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedQueue {
    version: u32,
    order: QueueOrder,
    items: Vec<PersistedQueueItem>,
}

/// Fail-closed persistence handle for [`PlayQueue`] (`queue.json`).
#[derive(Clone, Debug, Default)]
pub struct QueueStore {
    items: Vec<QueueItem>,
    order: QueueOrder,
    backing_path: Option<PathBuf>,
    write_blocked: bool,
    warned_write_blocked: bool,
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
            Ok(Some((items, order))) => Self {
                items,
                order,
                backing_path: Some(path.to_path_buf()),
                write_blocked: false,
                warned_write_blocked: false,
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
                    write_blocked: true,
                    warned_write_blocked: false,
                    ..Self::default()
                }
            }
        }
    }

    pub fn is_write_blocked(&self) -> bool {
        self.write_blocked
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
        let next_items = filter_persistable_items(queue.items());
        let next_order = queue.order();
        if self.items == next_items && self.order == next_order {
            return Ok(false);
        }
        if self.write_blocked {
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
        let (disk, disk_order) = match read_queue_file(path) {
            Ok(existing) => existing.unwrap_or_default(),
            Err(err) => {
                self.write_blocked = true;
                return Err(err);
            }
        };
        let order = if next_order == self.order {
            disk_order
        } else {
            next_order
        };
        if disk == self.items {
            write_persisted_queue(path, &next_items, order)?;
        } else {
            let merged = merge_window_edits(&self.items, &next_items, disk);
            if merged.len() > MAX_QUEUE_ITEMS {
                return Err(QueueStoreError::QuotaExceeded);
            }
            write_persisted_queue(path, &merged, order)?;
        }
        // Keep the local baseline. Otherwise the next local edit would look like
        // an explicit deletion of everything added by a sibling.
        self.items = next_items;
        self.order = next_order;
        Ok(true)
    }

    /// Explicitly writes `queue` to `path` unless this store is `write_blocked`.
    pub fn save_to(&self, path: &Path, queue: &PlayQueue) -> Result<(), QueueStoreError> {
        if self.write_blocked {
            return Err(QueueStoreError::WriteBlocked);
        }
        let items = filter_persistable_items(queue.items());
        write_persisted_queue(path, &items, queue.order())
    }
}

impl super::Store {
    /// Backing data directory associated with this store, when loaded from disk.
    pub fn backing_dir(&self) -> Option<&Path> {
        self.backing_dir.as_deref()
    }
}

fn read_queue_file(path: &Path) -> Result<Option<(Vec<QueueItem>, QueueOrder)>, QueueStoreError> {
    let file = match fs_util::retry_sharing_violation(|| std::fs::File::open(path)) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(QueueStoreError::Io),
    };
    let mut bytes = Vec::new();
    file.take(MAX_QUEUE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| QueueStoreError::Io)?;
    if bytes.len() > MAX_QUEUE_BYTES {
        return Err(QueueStoreError::TooLarge);
    }
    let decoded: PersistedQueue = bounded_json::decode(&bytes, MAX_QUEUE_BYTES)?;
    validate_persisted_queue(decoded).map(Some)
}

fn validate_persisted_queue(
    persisted: PersistedQueue,
) -> Result<(Vec<QueueItem>, QueueOrder), QueueStoreError> {
    if persisted.version != QUEUE_SCHEMA_VERSION {
        return Err(QueueStoreError::InvalidSchema);
    }
    if persisted.items.len() > MAX_QUEUE_ITEMS {
        return Err(QueueStoreError::QuotaExceeded);
    }
    let mut items = Vec::with_capacity(persisted.items.len());
    let mut seen = HashSet::with_capacity(persisted.items.len());
    for raw in persisted.items {
        if raw.uri.is_empty()
            || raw.uri.len() > MAX_URI_BYTES
            || raw.title.len() > MAX_TITLE_BYTES
            || raw.uri.chars().any(is_forbidden_char)
            || raw.title.chars().any(is_forbidden_char)
        {
            return Err(QueueStoreError::InvalidSchema);
        }
        let uri = MediaUri::parse_persisted(&raw.uri);
        if !is_persistable_uri(&uri) {
            return Err(QueueStoreError::InvalidSchema);
        }
        if seen.insert(uri.clone()) {
            let title = if raw.title.trim().is_empty() {
                uri.display_name()
            } else {
                raw.title
            };
            items.push(QueueItem::new(uri, title, raw.kind));
        }
    }
    Ok((items, persisted.order))
}

fn merge_window_edits(
    base: &[QueueItem],
    local: &[QueueItem],
    mut disk: Vec<QueueItem>,
) -> Vec<QueueItem> {
    let previous: HashSet<_> = base.iter().map(|item| &item.uri).collect();
    let present: HashSet<_> = disk.iter().map(|item| &item.uri).collect();
    if let Some(appended) = local.strip_prefix(base) {
        // An append or playback-mode change should not undo a sibling's reorder.
        let additions: Vec<_> = appended
            .iter()
            .filter(|item| !present.contains(&item.uri))
            .cloned()
            .collect();
        disk.extend(additions);
        return disk;
    }

    let selected: HashSet<_> = local.iter().map(|item| &item.uri).collect();
    if base
        .iter()
        .filter(|item| selected.contains(&item.uri))
        .eq(local)
    {
        // A pure deletion has no say in the order chosen by another window.
        disk.retain(|item| !previous.contains(&item.uri) || selected.contains(&item.uri));
        return disk;
    }

    // Respect local moves without resurrecting a sibling's deletions or
    // dropping items this window has never seen.
    let mut merged: Vec<_> = local
        .iter()
        .filter(|item| !previous.contains(&item.uri) || present.contains(&item.uri))
        .cloned()
        .collect();
    merged.extend(
        disk.into_iter()
            .filter(|item| !previous.contains(&item.uri) && !selected.contains(&item.uri)),
    );
    merged
}

fn write_persisted_queue(
    path: &Path,
    items: &[QueueItem],
    order: QueueOrder,
) -> Result<(), QueueStoreError> {
    let wire_items: Vec<PersistedQueueItem> = items
        .iter()
        .map(|item| PersistedQueueItem {
            uri: item.uri.to_uri_string(),
            title: item.title.clone(),
            kind: item.kind,
        })
        .collect();
    let payload = PersistedQueue {
        version: QUEUE_SCHEMA_VERSION,
        order,
        items: wire_items,
    };
    let bytes = bounded_json::encode(&payload, MAX_QUEUE_BYTES).map_err(|e| match e {
        BoundedJsonError::QuotaExceeded => QueueStoreError::QuotaExceeded,
        BoundedJsonError::Invalid => QueueStoreError::InvalidSchema,
    })?;
    fs_util::atomic_write(path, &bytes).map_err(|_| QueueStoreError::Io)
}

fn filter_persistable_items(items: &[QueueItem]) -> Vec<QueueItem> {
    let mut out = Vec::with_capacity(items.len().min(MAX_QUEUE_ITEMS));
    let mut seen = HashSet::with_capacity(items.len().min(MAX_QUEUE_ITEMS));
    for item in items {
        if out.len() >= MAX_QUEUE_ITEMS {
            break;
        }
        if !is_persistable_uri(&item.uri) {
            continue;
        }
        let encoded_uri = item.uri.to_uri_string();
        if encoded_uri.is_empty()
            || encoded_uri.len() > MAX_URI_BYTES
            || encoded_uri.chars().any(is_forbidden_char)
        {
            continue;
        }
        if !seen.insert(item.uri.clone()) {
            continue;
        }
        let title = sanitize_title(&item.title).unwrap_or_else(|| {
            sanitize_title(&item.uri.display_name()).unwrap_or_else(|| "Media".into())
        });
        out.push(QueueItem::new(item.uri.clone(), title, item.kind));
    }
    out
}

fn is_persistable_uri(uri: &MediaUri) -> bool {
    if !uri.may_share_identity() {
        return false;
    }
    match uri {
        MediaUri::Local(path) => !path.as_os_str().is_empty(),
        MediaUri::HttpUrl(url) => validate_stream_url(url).is_ok(),
        MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } => !plugin_id.is_empty() && !source_id.is_empty() && !entry_id.is_empty(),
    }
}

fn is_forbidden_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
}

fn sanitize_title(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len().min(MAX_TITLE_BYTES));
    let mut pending_space = false;
    for ch in raw.chars() {
        if is_forbidden_char(ch) {
            if matches!(ch, '\t' | '\n' | '\r') && !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        let extra = usize::from(pending_space) + ch.len_utf8();
        if out.len() + extra > MAX_TITLE_BYTES {
            break;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    (!out.is_empty()).then_some(out)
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
    }
}
