//! Persistent pinned location bookmarks (`<data_dir>/locations.json`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

use crate::bounded_json;
use crate::fs_util;
use crate::media_uri::MediaUri;

const MAX_LOCATIONS_JSON_BYTES: usize = 512 * 1024;
const MAX_LOCATIONS_BOOKMARKS: usize = 256;

/// User-pinned local folder, network share, or `MediaSource` plugin folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinnedBookmark {
    pub id: String,
    pub name: String,
    pub uri: MediaUri,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedLocations {
    #[serde(default)]
    bookmarks: Vec<PinnedBookmark>,
}

#[derive(Serialize)]
struct PersistedLocationsRef<'a> {
    bookmarks: &'a [PinnedBookmark],
}

fn has_control_or_bidi(text: &str) -> bool {
    text.chars().any(|ch| {
        ch.is_control()
            || matches!(
                ch,
                '\u{061C}'
                    | '\u{200E}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
            )
    })
}

fn media_uri_has_control_or_bidi(uri: &MediaUri) -> bool {
    match uri {
        MediaUri::Local(path) => has_control_or_bidi(&path.to_string_lossy()),
        MediaUri::HttpUrl(raw) => has_control_or_bidi(raw),
        MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } => {
            has_control_or_bidi(plugin_id)
                || has_control_or_bidi(source_id)
                || has_control_or_bidi(entry_id)
        }
    }
}

/// Validates bookmark records at every disk boundary. A locations file is user
/// input and must not be allowed to inject display controls or an unbounded list
/// into the catalog. Invalid records are rejected as a whole so the original
/// file remains available for manual recovery.
fn validate_bookmarks(bookmarks: &[PinnedBookmark]) -> std::io::Result<()> {
    if bookmarks.len() > MAX_LOCATIONS_BOOKMARKS {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "locations.json contains too many bookmarks",
        ));
    }
    let mut ids = BTreeSet::new();
    for bookmark in bookmarks {
        let id = bookmark.id.trim();
        if id.is_empty()
            || id.len() > 64
            || has_control_or_bidi(&bookmark.id)
            || !ids.insert(id.to_owned())
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "locations.json contains an invalid or duplicate bookmark id",
            ));
        }
        let name = bookmark.name.trim();
        if name.is_empty() || name.len() > 256 || has_control_or_bidi(&bookmark.name) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "locations.json contains an invalid bookmark name",
            ));
        }
        if let Some(folder_id) = &bookmark.folder_id
            && (folder_id.len() > 512 || has_control_or_bidi(folder_id))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "locations.json contains an invalid bookmark folder id",
            ));
        }
        let uri = bookmark.uri.to_uri_string();
        if uri.is_empty()
            || uri.len() > 8192
            || has_control_or_bidi(&uri)
            || media_uri_has_control_or_bidi(&bookmark.uri)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "locations.json contains an invalid bookmark URI",
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum WriteBlock {
    None = 0,
    Unreadable = 1,
    RestoreConflict = 2,
}

#[derive(Debug, Default)]
struct WriteBlockCell(AtomicU8);

impl WriteBlockCell {
    fn new(block: WriteBlock) -> Self {
        Self(AtomicU8::new(block as u8))
    }

    fn get(&self) -> WriteBlock {
        match self.0.load(Ordering::Acquire) {
            1 => WriteBlock::Unreadable,
            2 => WriteBlock::RestoreConflict,
            _ => WriteBlock::None,
        }
    }

    fn set(&self, block: WriteBlock) {
        self.0.store(block as u8, Ordering::Release);
    }

    fn mark_unreadable(&self) {
        let _ = self.0.compare_exchange(
            WriteBlock::None as u8,
            WriteBlock::Unreadable as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
}

impl Clone for WriteBlockCell {
    fn clone(&self) -> Self {
        Self::new(self.get())
    }
}

/// Persistent store for pinned bookmarks (`<data_dir>/locations.json`).
#[derive(Clone, Debug, Default)]
pub struct LocationStore {
    pub bookmarks: Vec<PinnedBookmark>,
    backing_path: Option<PathBuf>,
    write_block: WriteBlockCell,
}

impl PartialEq for LocationStore {
    fn eq(&self, other: &Self) -> bool {
        self.bookmarks == other.bookmarks
    }
}

impl Eq for LocationStore {}

impl LocationStore {
    pub fn file_path() -> Option<PathBuf> {
        fs_util::data_dir().map(|d| d.join("locations.json"))
    }

    pub fn load() -> Self {
        Self::file_path()
            .map(|p| Self::load_from(&p))
            .unwrap_or_else(|| Self {
                write_block: WriteBlockCell::new(WriteBlock::Unreadable),
                ..Self::default()
            })
    }

    pub fn load_from(path: &Path) -> Self {
        if !matches!(crate::profile_restore::pending(path), Ok(false)) {
            return Self {
                backing_path: Some(path.to_owned()),
                write_block: WriteBlockCell::new(WriteBlock::RestoreConflict),
                ..Self::default()
            };
        }
        let mut store = match fs_util::read_regular_file_bounded(path, MAX_LOCATIONS_JSON_BYTES) {
            Ok(Some(bytes)) => {
                match bounded_json::decode::<PersistedLocations>(&bytes, MAX_LOCATIONS_JSON_BYTES) {
                    Ok(parsed) => match validate_bookmarks(&parsed.bookmarks) {
                        Ok(()) => Self {
                            bookmarks: parsed.bookmarks,
                            backing_path: None,
                            write_block: WriteBlockCell::new(WriteBlock::None),
                        },
                        Err(e) => {
                            log::warn!(
                                "validating locations from {} failed ({e}); keeping file intact and blocking writes",
                                path.display()
                            );
                            Self {
                                write_block: WriteBlockCell::new(WriteBlock::Unreadable),
                                ..Self::default()
                            }
                        }
                    },
                    Err(e) => {
                        log::warn!(
                            "parsing locations from {} failed ({e}); keeping file intact and blocking writes",
                            path.display()
                        );
                        Self {
                            write_block: WriteBlockCell::new(WriteBlock::Unreadable),
                            ..Self::default()
                        }
                    }
                }
            }
            Ok(None) => Self::default(),
            Err(e) => {
                log::warn!(
                    "reading locations from {} failed ({e}); keeping file intact and blocking writes",
                    path.display()
                );
                Self {
                    write_block: WriteBlockCell::new(WriteBlock::Unreadable),
                    ..Self::default()
                }
            }
        };
        store.backing_path = Some(path.to_path_buf());
        store
    }

    fn refresh_path(&mut self) -> Option<PathBuf> {
        // A valid file may be the partially installed backup. Only a new
        // session can adopt it, never a routine cross-window refresh.
        if self.has_restore_conflict() {
            return None;
        }
        let path = self.persistence_path()?;
        if !matches!(crate::profile_restore::pending(&path), Ok(false)) {
            self.block_writes();
            return None;
        }
        Some(path)
    }

    pub fn reload(&mut self) {
        let Some(path) = self.refresh_path() else {
            return;
        };
        match fs_util::read_regular_file_bounded(&path, MAX_LOCATIONS_JSON_BYTES) {
            Ok(Some(bytes)) => {
                match bounded_json::decode::<PersistedLocations>(&bytes, MAX_LOCATIONS_JSON_BYTES) {
                    Ok(disk) => match validate_bookmarks(&disk.bookmarks) {
                        Ok(()) => {
                            self.bookmarks = disk.bookmarks;
                            self.write_block.set(WriteBlock::None);
                        }
                        Err(e) => {
                            log::warn!(
                                "validating reloaded locations from {} failed ({e}); keeping file intact and blocking writes",
                                path.display()
                            );
                            self.write_block.set(WriteBlock::Unreadable);
                        }
                    },
                    Err(e) => {
                        log::warn!(
                            "reloading locations from {} failed ({e}); keeping file intact and blocking writes",
                            path.display()
                        );
                        self.write_block.set(WriteBlock::Unreadable);
                    }
                }
            }
            Ok(None) => {
                self.bookmarks.clear();
                self.write_block.set(WriteBlock::None);
            }
            Err(e) => {
                log::warn!(
                    "reloading locations from {} failed ({e}); keeping file intact and blocking writes",
                    path.display()
                );
                self.write_block.set(WriteBlock::Unreadable);
            }
        }
    }

    pub fn is_write_blocked(&self) -> bool {
        self.write_block.get() != WriteBlock::None
    }

    /// Protect a disk file after a restore conflict or incomplete rollback.
    pub fn block_writes(&mut self) {
        self.write_block.set(WriteBlock::RestoreConflict);
    }

    pub fn has_restore_conflict(&self) -> bool {
        self.write_block.get() == WriteBlock::RestoreConflict
    }

    /// Destination of both normal saves and portable backup restores.
    pub fn persistence_path(&self) -> Option<PathBuf> {
        self.backing_path.clone()
    }

    /// Replaces all pinned bookmarks, persisting to `locations.json` BEFORE mutating
    /// in-memory state. Fails closed if the backing file is write-blocked or cannot be written.
    pub fn replace_bookmarks(&mut self, bookmarks: Vec<PinnedBookmark>) -> std::io::Result<usize> {
        if self.is_write_blocked() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "locations.json is write-blocked",
            ));
        }
        validate_bookmarks(&bookmarks)?;
        let next = Self {
            bookmarks,
            backing_path: self.backing_path.clone(),
            write_block: WriteBlockCell::new(WriteBlock::None),
        };
        if let Some(path) = next.persistence_path()
            && let Err(err) = next.save_to(&path)
        {
            if next.is_write_blocked() {
                self.write_block.mark_unreadable();
            }
            log::error!("saving locations to {} failed: {err}", path.display());
            return Err(err);
        }
        let count = next.bookmarks.len();
        self.bookmarks = next.bookmarks;
        Ok(count)
    }

    pub fn save(&self) {
        if self.is_write_blocked() {
            log::warn!("refusing to overwrite unreadable or corrupt locations.json");
            return;
        }
        let target = self.persistence_path();
        let Some(path) = target else { return };
        if let Err(e) = self.save_to(&path) {
            log::error!("saving locations to {} failed: {e}", path.display());
        }
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if self.is_write_blocked() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "locations.json is write-blocked",
            ));
        }
        let _guard = crate::profile_restore::guard_save(path)?;
        let existing = match fs_util::read_regular_utf8_bounded(path, MAX_LOCATIONS_JSON_BYTES) {
            Ok(existing) => existing,
            Err(err) => {
                if err.kind() == std::io::ErrorKind::InvalidData {
                    self.write_block.mark_unreadable();
                }
                return Err(err);
            }
        };
        let json = match self.to_persisted_json(existing.as_deref()) {
            Ok(json) => json,
            Err(err) => {
                if err.kind() == std::io::ErrorKind::InvalidData {
                    self.write_block.mark_unreadable();
                }
                return Err(err);
            }
        };
        fs_util::atomic_write(path, json)
    }

    /// Validate a restore's original file with the same parser used at startup.
    pub fn to_persisted_json(&self, original: Option<&str>) -> std::io::Result<String> {
        validate_bookmarks(&self.bookmarks)?;
        if let Some(text) = original {
            bounded_json::decode::<PersistedLocations>(text.as_bytes(), MAX_LOCATIONS_JSON_BYTES)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        }
        let json = serde_json::to_string_pretty(&PersistedLocationsRef {
            bookmarks: &self.bookmarks,
        })
        .map_err(std::io::Error::other)?;
        if json.len() > MAX_LOCATIONS_JSON_BYTES {
            return Err(std::io::Error::other(format!(
                "locations.json exceeds {MAX_LOCATIONS_JSON_BYTES} bytes"
            )));
        }
        Ok(json)
    }

    pub fn add_bookmark(&mut self, bookmark: PinnedBookmark) -> std::io::Result<()> {
        let mut next = self.bookmarks.clone();
        if let Some(existing) = next.iter_mut().find(|b| {
            b.id == bookmark.id || (b.uri == bookmark.uri && b.folder_id == bookmark.folder_id)
        }) {
            *existing = bookmark;
        } else {
            next.push(bookmark);
        }
        self.replace_bookmarks(next)?;
        Ok(())
    }

    pub fn remove_bookmark(&mut self, id: &str) -> std::io::Result<bool> {
        let mut next = self.bookmarks.clone();
        next.retain(|b| b.id != id);
        if next.len() == self.bookmarks.len() {
            return Ok(false);
        }
        self.replace_bookmarks(next)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::{LocationStore, MediaUri, PinnedBookmark};

    #[test]
    fn location_store_load_from_roundtrips_and_reloads_bookmarks() {
        let dir = crate::test_util::TestDir::new("loc-store");
        let file = dir.join("locations.json");

        std::fs::write(
            &file,
            r#"{
                "bookmarks": [
                    { "id": "bm-1", "name": "NAS Movies", "uri": "iris-plugin://iris.webdav/home-nas/%2FMovies" }
                ]
            }"#,
        )
        .unwrap();

        let mut store = LocationStore::load_from(&file);
        assert_eq!(store.bookmarks.len(), 1);
        assert_eq!(
            store.bookmarks[0].uri,
            MediaUri::Plugin {
                plugin_id: "iris.webdav".into(),
                source_id: "home-nas".into(),
                entry_id: "/Movies".into(),
            }
        );

        let mut sibling = LocationStore::load_from(&file);
        store
            .add_bookmark(PinnedBookmark {
                id: "bm-2".into(),
                name: "Cloud Anime".into(),
                uri: MediaUri::Plugin {
                    plugin_id: "acme.cloud".into(),
                    source_id: "drive".into(),
                    entry_id: "root".into(),
                },
                folder_id: Some("folder-42".into()),
            })
            .unwrap();

        sibling.reload();
        assert_eq!(sibling.bookmarks.len(), 2);
        assert_eq!(sibling.bookmarks[1].folder_id.as_deref(), Some("folder-42"));

        assert!(sibling.remove_bookmark("bm-1").unwrap());
        assert_eq!(LocationStore::load_from(&file).bookmarks.len(), 1);
    }

    #[test]
    fn corrupt_locations_file_blocks_writes_instead_of_overwriting() {
        let dir = crate::test_util::TestDir::new("loc-store-corrupt");
        let file = dir.join("locations.json");
        let corrupt = r#"{ "bookmarks": [ broken json "#;
        std::fs::write(&file, corrupt).unwrap();

        let mut store = LocationStore::load_from(&file);
        assert!(store.bookmarks.is_empty());
        store
            .add_bookmark(PinnedBookmark {
                id: "bm-new".into(),
                name: "Should Not Clobber".into(),
                uri: MediaUri::from(dir.join("local")),
                folder_id: None,
            })
            .unwrap_err();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), corrupt);
        let err = store
            .replace_bookmarks(vec![PinnedBookmark {
                id: "bm-replace".into(),
                name: "Blocked".into(),
                uri: MediaUri::from(dir.join("other")),
                folder_id: None,
            }])
            .expect_err("write-blocked store must reject replace_bookmarks");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(store.bookmarks.is_empty());
        let err = store
            .save_to(&file)
            .expect_err("write-blocked store must reject direct save_to");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), corrupt);
    }

    #[test]
    fn rollback_failure_survives_reload_of_valid_and_absent_files() {
        let dir = crate::test_util::TestDir::new("loc-store-rollback");
        let path = dir.join("locations.json");
        let mut store = LocationStore::load_from(&path);
        store
            .add_bookmark(PinnedBookmark {
                id: "keep".into(),
                name: "Keep".into(),
                uri: MediaUri::from(dir.join("local")),
                folder_id: None,
            })
            .unwrap();
        store.block_writes();
        let other = r#"{ "bookmarks": [] }"#;
        std::fs::write(&path, other).unwrap();
        store.reload();
        assert!(store.is_write_blocked());
        assert_eq!(store.bookmarks[0].id, "keep");
        store.save();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), other);
        std::fs::remove_file(&path).unwrap();
        store.reload();
        assert!(store.is_write_blocked());
        assert!(store.replace_bookmarks(Vec::new()).is_err());
        assert!(!path.exists());

        // A routine read failure still clears after a successful reload.
        std::fs::write(&path, "{").unwrap();
        let mut repaired = LocationStore::load_from(&path);
        assert!(repaired.is_write_blocked());
        std::fs::write(&path, other).unwrap();
        repaired.reload();
        assert!(!repaired.is_write_blocked());
    }

    #[test]
    fn late_corruption_rejects_bookmark_mutations_without_publishing_them() {
        let dir = crate::test_util::TestDir::new("loc-bookmark-late-corruption");
        let path = dir.join("locations.json");
        let original = PinnedBookmark {
            id: "bm-1".into(),
            name: "Original".into(),
            uri: MediaUri::from(dir.join("one")),
            folder_id: None,
        };
        let mut store = LocationStore::load_from(&path);
        store.replace_bookmarks(vec![original.clone()]).unwrap();
        let mut other = LocationStore::load_from(&path);
        std::fs::write(&path, "broken").unwrap();
        store
            .add_bookmark(PinnedBookmark {
                name: "Updated".into(),
                ..original.clone()
            })
            .unwrap_err();
        other.remove_bookmark("bm-1").unwrap_err();
        assert_eq!(store.bookmarks, std::slice::from_ref(&original));
        assert_eq!(other.bookmarks, [original]);
        assert!(store.is_write_blocked() && other.is_write_blocked());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "broken");
    }

    #[test]
    fn replace_bookmarks_disk_write_failure_returns_err_and_preserves_memory() {
        let dir = crate::test_util::TestDir::new("loc-store-write-fail");
        let file = dir.join("locations.json");
        let mut store = LocationStore::load_from(&file);
        let original = PinnedBookmark {
            id: "bm-keep".into(),
            name: "Keep Me".into(),
            uri: MediaUri::from(dir.join("keep")),
            folder_id: None,
        };
        store.add_bookmark(original.clone()).unwrap();
        assert_eq!(store.bookmarks, vec![original.clone()]);

        // Replace backing file with a directory so save_to fails closed.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir_all(&file).unwrap();

        let replacement = vec![PinnedBookmark {
            id: "bm-new".into(),
            name: "Should Not Commit".into(),
            uri: MediaUri::from(dir.join("new")),
            folder_id: None,
        }];
        let err = store
            .replace_bookmarks(replacement.clone())
            .expect_err("unwritable locations.json target must fail closed");
        assert_eq!(err.kind(), std::io::ErrorKind::IsADirectory);
        assert!(!store.is_write_blocked());
        assert_eq!(store.bookmarks, vec![original]);

        // Removing the directory obstruction allows subsequent saves to succeed without restart.
        std::fs::remove_dir_all(&file).unwrap();
        assert_eq!(store.replace_bookmarks(replacement.clone()).unwrap(), 1);
        assert_eq!(store.bookmarks, replacement);
    }

    #[test]
    fn forward_compat_unknown_fields_duplicate_keys_and_late_corruption_fail_closed() {
        let dir = crate::test_util::TestDir::new("loc-store-forward-compat");
        let file = dir.join("locations.json");

        // 1. Unknown top-level field or unknown bookmark field blocks writes at load.
        let future_root = r#"{"bookmarks":[],"future_root":true}"#;
        std::fs::write(&file, future_root).unwrap();
        let store = LocationStore::load_from(&file);
        assert!(store.is_write_blocked());

        let future_item = r#"{"bookmarks":[{"id":"bm-1","name":"NAS","uri":"https://example.com/a","future_icon":"star"}]}"#;
        std::fs::write(&file, future_item).unwrap();
        let store = LocationStore::load_from(&file);
        assert!(store.is_write_blocked());

        // 2. Duplicate keys fail closed at load.
        let dup_keys = r#"{"bookmarks":[],"bookmarks":[]}"#;
        std::fs::write(&file, dup_keys).unwrap();
        assert!(LocationStore::load_from(&file).is_write_blocked());

        // 3. Late corruption / future schema written after startup blocks save_to without clobbering.
        std::fs::write(&file, r#"{"bookmarks":[]}"#).unwrap();
        let mut live = LocationStore::load_from(&file);
        assert!(!live.is_write_blocked());
        std::fs::write(&file, future_item).unwrap();
        let err = live.save_to(&file).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(live.is_write_blocked());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), future_item);

        // Subsequent add_bookmark stays blocked and never clobbers disk.
        live.add_bookmark(PinnedBookmark {
            id: "bm-new".into(),
            name: "New".into(),
            uri: MediaUri::from(dir.join("new")),
            folder_id: None,
        })
        .unwrap_err();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), future_item);
    }

    #[test]
    fn invalid_bookmark_records_block_load_and_reject_mutations() {
        let dir = crate::test_util::TestDir::new("loc-store-record-limits");
        let file = dir.join("locations.json");
        for raw in [
            r#"{"bookmarks":[{"id":"","name":"Name","uri":"file:///tmp/a"}]}"#,
            r#"{"bookmarks":[{"id":"bm-1","name":"Name\u202e","uri":"file:///tmp/a"}]}"#,
            r#"{"bookmarks":[{"id":"bm-1","name":"Name","uri":"file:///tmp/a"},{"id":"bm-1","name":"Other","uri":"file:///tmp/b"}]}"#,
            r#"{"bookmarks":[{"id":"bm-1","name":"Name","uri":"file:///tmp/a\u0000"}]}"#,
        ] {
            std::fs::write(&file, raw).unwrap();
            let mut store = LocationStore::load_from(&file);
            assert!(store.is_write_blocked(), "{raw}");
            assert!(
                store
                    .replace_bookmarks(Vec::new())
                    .expect_err("invalid records must block writes")
                    .kind()
                    == std::io::ErrorKind::PermissionDenied
            );
            assert_eq!(std::fs::read_to_string(&file).unwrap(), raw);
        }

        let too_many = (0..=256)
            .map(|i| {
                format!(
                    "{{\"id\":\"bm-{i}\",\"name\":\"Bookmark {i}\",\"uri\":\"file:///tmp/{i}\"}}"
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let raw = format!("{{\"bookmarks\":[{too_many}]}}");
        std::fs::write(&file, &raw).unwrap();
        assert!(LocationStore::load_from(&file).is_write_blocked());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), raw);
    }
}
