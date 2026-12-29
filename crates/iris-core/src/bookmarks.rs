//! Persistent pinned location bookmarks (`<data_dir>/locations.json`).

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::bounded_json;
use crate::fs_util;
use crate::media_uri::{MediaUri, has_malformed_percent_escape, parse_http_identity};
use crate::text::has_control_or_bidi;
use crate::write_guard::{WriteGuard, save_fail_closed_json};

pub(crate) const MAX_LOCATIONS_JSON_BYTES: usize = 512 * 1024;
pub(crate) const MAX_LOCATIONS_BOOKMARKS: usize = 256;

/// User-pinned local folder, network share, or `MediaSource` plugin folder.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinnedBookmark {
    pub id: String,
    pub name: String,
    #[serde(deserialize_with = "deserialize_bookmark_uri")]
    pub uri: MediaUri,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
}

fn deserialize_bookmark_uri<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<MediaUri, D::Error> {
    let raw = String::deserialize(deserializer)?;
    let uri = MediaUri::parse(&raw);
    // The general parser treats broken escapes as literal '%' and missing or
    // undecodable entries as empty. Only an explicitly encoded source root
    // denotes that location.
    if let MediaUri::Plugin { entry_id, .. } = &uri
        && (has_malformed_percent_escape(&raw)
            || (entry_id.is_empty() && uri.to_uri_string() != raw))
    {
        return Err(serde::de::Error::custom("invalid plugin bookmark URI"));
    }
    Ok(uri)
}

impl PinnedBookmark {
    fn valid_identity(&self, require_shareable_identity: bool) -> bool {
        match &self.uri {
            MediaUri::Plugin {
                plugin_id,
                source_id,
                entry_id,
            } if entry_id.is_empty() => {
                // SourcePage can identify a root with None or an explicit
                // empty folder ID. Preserve the exact value for browsing.
                !plugin_id.is_empty()
                    && !source_id.is_empty()
                    && self.folder_id.as_deref().is_none_or(str::is_empty)
            }
            // Private URLs may stay on disk, but malformed URLs may not.
            MediaUri::HttpUrl(raw) if !require_shareable_identity => {
                parse_http_identity(raw).is_some()
            }
            uri => uri.may_share_identity(),
        }
    }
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

/// Validates bookmark records at every disk and backup boundary, optionally
/// requiring shareable (non-private/non-tokenized) URIs and returning normalized
/// copies with trimmed `id`/`name`.
pub(crate) fn validate_and_normalize_bookmarks(
    bookmarks: &[PinnedBookmark],
    require_shareable_identity: bool,
) -> Result<Vec<PinnedBookmark>, String> {
    if bookmarks.len() > MAX_LOCATIONS_BOOKMARKS {
        return Err(format!(
            "bookmark count {} exceeds limit {MAX_LOCATIONS_BOOKMARKS}",
            bookmarks.len()
        ));
    }
    let mut ids = BTreeSet::new();
    let mut normalized = Vec::with_capacity(bookmarks.len());
    for bookmark in bookmarks {
        let id = bookmark.id.trim();
        if id.is_empty() || id.len() > 64 || has_control_or_bidi(&bookmark.id) {
            return Err(format!("invalid bookmark id {:?}", bookmark.id));
        }
        if !ids.insert(id.to_owned()) {
            return Err(format!("duplicate bookmark id {id:?}"));
        }
        let name = bookmark.name.trim();
        if name.is_empty() || name.len() > 256 || has_control_or_bidi(&bookmark.name) {
            return Err(format!("invalid bookmark name for {id:?}"));
        }
        if let Some(folder_id) = &bookmark.folder_id
            && (folder_id.len() > 512 || has_control_or_bidi(folder_id))
        {
            return Err(format!("invalid bookmark folder_id for {id:?}"));
        }
        let uri = bookmark.uri.to_uri_string();
        if uri.is_empty()
            || uri.len() > 8192
            || has_control_or_bidi(&uri)
            || bookmark.uri.has_control_or_bidi()
            || !bookmark.valid_identity(require_shareable_identity)
        {
            return Err(format!(
                "bookmark {id:?} URI is invalid, private, or contains disallowed characters"
            ));
        }
        normalized.push(PinnedBookmark {
            id: id.to_owned(),
            name: name.to_owned(),
            uri: bookmark.uri.clone(),
            folder_id: bookmark.folder_id.clone(),
        });
    }
    Ok(normalized)
}

fn validate_bookmarks(bookmarks: &[PinnedBookmark]) -> std::io::Result<()> {
    validate_and_normalize_bookmarks(bookmarks, false)
        .map(|_| ())
        .map_err(|reason| std::io::Error::new(std::io::ErrorKind::InvalidData, reason))
}

/// Persistent store for pinned bookmarks (`<data_dir>/locations.json`).
#[derive(Clone, Debug, Default)]
pub struct LocationStore {
    pub bookmarks: Vec<PinnedBookmark>,
    backing_path: Option<PathBuf>,
    write_guard: WriteGuard,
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

    fn decode(bytes: &[u8]) -> io::Result<Vec<PinnedBookmark>> {
        let parsed: PersistedLocations = bounded_json::decode(bytes, MAX_LOCATIONS_JSON_BYTES)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        validate_bookmarks(&parsed.bookmarks)?;
        Ok(parsed.bookmarks)
    }

    pub(crate) fn validate_persisted_bytes(bytes: &[u8]) -> Result<(), String> {
        Self::decode(bytes)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }

    pub fn load() -> Self {
        Self::file_path()
            .map(|p| Self::load_from(&p))
            .unwrap_or_else(|| Self {
                write_guard: WriteGuard::load_error(),
                ..Self::default()
            })
    }

    pub fn load_from(path: &Path) -> Self {
        let mut store = Self {
            backing_path: Some(path.to_owned()),
            ..Self::default()
        };
        store.reload();
        store
    }

    fn refresh_path(&mut self) -> Option<PathBuf> {
        // A valid file may be the partially installed backup. Only a new
        // session can adopt it, never a routine cross-window refresh.
        if self.has_restore_conflict() {
            return None;
        }
        let path = self.persistence_path()?;
        if crate::profile_restore::is_restore_pending(&path) {
            self.block_writes();
            return None;
        }
        Some(path)
    }

    pub fn reload(&mut self) {
        let Some(path) = self.refresh_path() else {
            return;
        };
        match fs_util::read_regular_file_bounded(&path, MAX_LOCATIONS_JSON_BYTES)
            .and_then(|bytes| bytes.as_deref().map(Self::decode).transpose())
        {
            Ok(bookmarks) => {
                self.bookmarks = bookmarks.unwrap_or_default();
                self.write_guard.clear();
            }
            Err(e) => {
                log::warn!(
                    "reading locations from {} failed ({e}); keeping file intact and blocking writes",
                    path.display()
                );
                self.write_guard.mark_load_error();
            }
        }
    }

    pub fn is_write_blocked(&self) -> bool {
        self.write_guard.is_blocked()
    }

    /// Protect a disk file after a restore conflict or incomplete rollback.
    pub fn block_writes(&mut self) {
        self.write_guard.mark_restore_conflict();
    }

    pub fn has_restore_conflict(&self) -> bool {
        self.write_guard.has_restore_conflict()
    }

    /// Destination of both normal saves and portable backup restores.
    pub fn persistence_path(&self) -> Option<PathBuf> {
        self.backing_path.clone()
    }

    /// Replaces all pinned bookmarks, persisting to `locations.json` BEFORE mutating
    /// in-memory state. Fails closed if the backing file is write-blocked or cannot be written.
    pub fn replace_bookmarks(&mut self, bookmarks: Vec<PinnedBookmark>) -> std::io::Result<usize> {
        self.edit_bookmarks(|items| {
            *items = bookmarks;
            Ok(items.len())
        })
    }

    /// Read and edit the current list under the profile lock. Publish only after
    /// atomic_write succeeds, keeping invalid input distinct from damaged disk data.
    fn edit_bookmarks<T>(
        &mut self,
        edit: impl FnOnce(&mut Vec<PinnedBookmark>) -> io::Result<T>,
    ) -> io::Result<T> {
        if self.is_write_blocked() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let apply = |mut items: Vec<PinnedBookmark>| {
            let result = edit(&mut items)?;
            validate_bookmarks(&items)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
            Ok::<_, io::Error>((items, result))
        };
        let (items, result) = if let Some(path) = &self.backing_path {
            save_fail_closed_json(
                path,
                &self.write_guard,
                "locations.json",
                MAX_LOCATIONS_JSON_BYTES,
                |existing| {
                    let disk = existing
                        .map(|s| Self::decode(s.as_bytes()))
                        .transpose()?
                        .unwrap_or_default();
                    let next = apply(disk)?;
                    Ok((Self::encode(&next.0)?, next))
                },
            )
            .inspect_err(|err| {
                if err.kind() == io::ErrorKind::ResourceBusy {
                    self.reload();
                }
            })?
        } else {
            apply(self.bookmarks.clone())?
        };
        self.bookmarks = items;
        Ok(result)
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
        save_fail_closed_json(
            path,
            &self.write_guard,
            "locations.json",
            MAX_LOCATIONS_JSON_BYTES,
            |existing| Ok((self.to_persisted_json(existing)?, ())),
        )
    }

    /// Validate a restore's original file with the same parser used at startup.
    pub fn to_persisted_json(&self, original: Option<&str>) -> std::io::Result<String> {
        validate_bookmarks(&self.bookmarks)?;
        if let Some(text) = original {
            Self::decode(text.as_bytes())?;
        }
        Self::encode(&self.bookmarks)
    }

    fn encode(bookmarks: &[PinnedBookmark]) -> io::Result<String> {
        let json = serde_json::to_string_pretty(&PersistedLocationsRef { bookmarks })
            .map_err(std::io::Error::other)?;
        if json.len() > MAX_LOCATIONS_JSON_BYTES {
            return Err(std::io::Error::other(format!(
                "locations.json exceeds {MAX_LOCATIONS_JSON_BYTES} bytes"
            )));
        }
        Ok(json)
    }

    /// Allocate a deterministic ID from the locked list, keeping an existing
    /// location's ID stable when it is pinned again.
    pub fn pin_bookmark(
        &mut self,
        name: String,
        uri: MediaUri,
        folder_id: Option<String>,
    ) -> io::Result<PinnedBookmark> {
        self.edit_bookmarks(|items| {
            if let Some(existing) = items
                .iter_mut()
                .find(|b| b.uri == uri && b.folder_id == folder_id)
            {
                existing.name = name;
                return Ok(existing.clone());
            }
            Ok(Self::append_bookmark(items, name, uri, folder_id))
        })
    }

    /// Undo a removal without renaming a location pinned by another window.
    /// Both the location check and ID allocation use the latest locked list.
    pub fn restore_bookmark(&mut self, removed: &PinnedBookmark) -> io::Result<bool> {
        self.edit_bookmarks(|items| {
            if items
                .iter()
                .any(|b| b.uri == removed.uri && b.folder_id == removed.folder_id)
            {
                return Ok(false);
            }
            Self::append_bookmark(
                items,
                removed.name.clone(),
                removed.uri.clone(),
                removed.folder_id.clone(),
            );
            Ok(true)
        })
    }

    fn append_bookmark(
        items: &mut Vec<PinnedBookmark>,
        name: String,
        uri: MediaUri,
        folder_id: Option<String>,
    ) -> PinnedBookmark {
        let id = (1..)
            .map(|n| format!("bm-{n}"))
            .find(|id| !items.iter().any(|bm| bm.id.trim() == id))
            .expect("finite bookmark list");
        let bookmark = PinnedBookmark {
            id,
            name,
            uri,
            folder_id,
        };
        items.push(bookmark.clone());
        bookmark
    }

    pub fn add_bookmark(&mut self, bookmark: PinnedBookmark) -> io::Result<()> {
        let expected = self.bookmarks.iter().find(|b| b.id == bookmark.id).cloned();
        self.edit_bookmarks(|items| {
            if items.iter().find(|b| b.id == bookmark.id) != expected.as_ref() {
                return Err(io::ErrorKind::ResourceBusy.into());
            }
            if let Some(existing) = items.iter_mut().find(|b| {
                b.id == bookmark.id || (b.uri == bookmark.uri && b.folder_id == bookmark.folder_id)
            }) {
                *existing = bookmark;
            } else {
                items.push(bookmark);
            }
            Ok(())
        })
    }

    /// The caller supplies the displayed record. A reload between clicks can
    /// already have replaced that ID in this window as well as on disk.
    pub fn remove_bookmark(&mut self, expected: &PinnedBookmark) -> io::Result<()> {
        self.edit_bookmarks(|items| {
            let Some(index) = items.iter().position(|b| b == expected) else {
                return Err(io::ErrorKind::ResourceBusy.into());
            };
            items.remove(index);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{LocationStore, MediaUri, PinnedBookmark};

    #[test]
    fn undo_reads_the_locked_list_and_keeps_other_windows_edits() {
        let dir = crate::test_util::TestDir::new("bookmark-undo");
        let file = dir.join("locations.json");
        let mut store = LocationStore::load_from(&file);
        let removed = store
            .pin_bookmark("Old".into(), MediaUri::from(dir.join("video")), None)
            .unwrap();
        store.remove_bookmark(&removed).unwrap();
        let mut sibling = LocationStore::load_from(&file);
        let other = sibling
            .pin_bookmark("Other".into(), MediaUri::from(dir.join("other")), None)
            .unwrap();
        assert_eq!(other.id, removed.id);
        let renamed = sibling
            .pin_bookmark("New".into(), removed.uri.clone(), None)
            .unwrap();
        assert!(!store.restore_bookmark(&removed).unwrap());
        assert_eq!(store.bookmarks, [other.clone(), renamed.clone()]);
        sibling.remove_bookmark(&renamed).unwrap();
        assert!(store.restore_bookmark(&removed).unwrap());
        let reloaded = LocationStore::load_from(&file);
        assert_eq!(reloaded.bookmarks[0], other);
        assert_eq!(reloaded.bookmarks[1].name, removed.name);
        assert_eq!(reloaded.bookmarks[1].uri, removed.uri);
        assert_ne!(reloaded.bookmarks[1].id, other.id);
    }

    #[test]
    fn location_store_load_from_roundtrips_and_reloads_bookmarks() {
        let dir = crate::test_util::TestDir::new("loc-store");
        let file = dir.join("locations.json");

        std::fs::write(
            &file,
            r#"{
                "bookmarks": [
                    { "id": "bm-1", "name": "NAS Movies", "uri": "iris-plugin://iris.webdav/home-nas/%2fMovies%25" }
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
                entry_id: "/Movies%".into(),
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

        let first = sibling.bookmarks[0].clone();
        sibling.remove_bookmark(&first).unwrap();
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
        other.remove_bookmark(&original).unwrap_err();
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
    fn late_semantic_corruption_blocks_bookmark_edits_saves_and_restore_rendering() {
        let dir = crate::test_util::TestDir::new("loc-late-semantic");
        let path = dir.join("locations.json");
        let original = PinnedBookmark {
            id: "bm-1".into(),
            name: "Original".into(),
            uri: MediaUri::from(dir.join("one")),
            folder_id: None,
        };
        let mut live = LocationStore::load_from(&path);
        live.add_bookmark(original.clone()).unwrap();
        let too_many = (0..=super::MAX_LOCATIONS_BOOKMARKS)
            .map(|i| PinnedBookmark {
                id: format!("bm-{i}"),
                ..original.clone()
            })
            .collect::<Vec<_>>();
        for damaged in [
            vec![original.clone(), original.clone()],
            vec![PinnedBookmark {
                name: "  ".into(),
                ..original.clone()
            }],
            too_many,
        ] {
            let raw = serde_json::json!({"bookmarks": damaged}).to_string();
            std::fs::write(&path, &raw).unwrap();
            assert!(LocationStore::load_from(&path).is_write_blocked());
            assert!(live.to_persisted_json(Some(&raw)).is_err());
            let direct = live.clone();
            assert!(direct.save_to(&path).is_err());
            assert!(direct.is_write_blocked());
            let mut editor = live.clone();
            let err = editor
                .add_bookmark(PinnedBookmark {
                    name: "New".into(),
                    ..original.clone()
                })
                .unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
            assert!(editor.is_write_blocked());
            assert_eq!(editor, live);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        }
    }

    #[test]
    fn invalid_bookmark_candidate_does_not_block_valid_disk_edits() {
        let dir = crate::test_util::TestDir::new("loc-invalid-input");
        let path = dir.join("locations.json");
        let mut store = LocationStore::load_from(&path);
        let uri = MediaUri::from(dir.join("one"));
        assert!(store.pin_bookmark(" ".into(), uri.clone(), None).is_err());
        assert!(!path.exists());
        assert!(store.bookmarks.is_empty() && !store.is_write_blocked());
        let first = store
            .pin_bookmark("First".into(), uri.clone(), None)
            .unwrap();
        let updated = store.pin_bookmark("Renamed".into(), uri, None).unwrap();
        assert_eq!(first.id, updated.id);
        assert_eq!(LocationStore::load_from(&path).bookmarks, [updated]);
    }

    #[test]
    fn damaged_locations_block_edits_and_restore_without_rewriting_ids() {
        let dir = crate::test_util::TestDir::new("loc-invalid-uri");
        let file = dir.join("locations.json");
        let mut clean = LocationStore::load_from(&file);
        let private = clean
            .pin_bookmark(
                "Private".into(),
                MediaUri::parse("https://example.org/watch?token=secret"),
                None,
            )
            .unwrap();
        assert_eq!(LocationStore::load_from(&file).bookmarks, [private]);
        for uri in [
            "https://",
            "https://example.org/clip%ZZ",
            "iris-plugin://iris.webdav//",
            "iris-plugin:///home/",
            "iris-plugin://iris.webdav/%ff/entry",
            "iris-plugin://iris.webdav/home/Movies%",
            "iris-plugin://iris.webdav/home%ZZ/Movies",
        ] {
            let raw =
                serde_json::json!({"bookmarks":[{"id":"bm-1","name":"NAS","uri":uri}]}).to_string();
            std::fs::write(&file, &raw).unwrap();
            assert!(LocationStore::load_from(&file).is_write_blocked(), "{uri}");
            assert!(clean.to_persisted_json(Some(&raw)).is_err(), "{uri}");
            let mut live = clean.clone();
            let err = live
                .pin_bookmark("New".into(), MediaUri::from(dir.join("new")), None)
                .unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
            assert!(live.is_write_blocked());
            assert_eq!(std::fs::read_to_string(&file).unwrap(), raw);
        }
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
