//! Persistent pinned location bookmarks (`<data_dir>/locations.json`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fs_util;
use crate::legacy::webdav;
use crate::media_uri::MediaUri;

/// User-pinned local folder, network share, or `MediaSource` plugin folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedBookmark {
    pub id: String,
    pub name: String,
    pub uri: MediaUri,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteBlock {
    Unreadable,
    RestoreConflict,
}

/// Persistent store for pinned bookmarks (`<data_dir>/locations.json`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LocationStore {
    #[serde(default)]
    pub bookmarks: Vec<PinnedBookmark>,
    #[serde(skip)]
    backing_path: Option<PathBuf>,
    #[serde(skip)]
    write_block: Option<WriteBlock>,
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
                write_block: Some(WriteBlock::Unreadable),
                ..Self::default()
            })
    }

    pub fn load_from(path: &Path) -> Self {
        if !matches!(crate::profile_restore::pending(path), Ok(false)) {
            return Self {
                backing_path: Some(path.to_owned()),
                write_block: Some(WriteBlock::RestoreConflict),
                ..Self::default()
            };
        }
        let mut store = match fs_util::retry_sharing_violation(|| std::fs::read_to_string(path)) {
            Ok(text) => match serde_json::from_str::<Self>(&text) {
                Ok(parsed) => parsed,
                Err(e) => {
                    log::warn!(
                        "parsing locations from {} failed ({e}); keeping file intact and blocking writes",
                        path.display()
                    );
                    Self {
                        write_block: Some(WriteBlock::Unreadable),
                        ..Self::default()
                    }
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => {
                log::warn!(
                    "reading locations from {} failed ({e}); keeping file intact and blocking writes",
                    path.display()
                );
                Self {
                    write_block: Some(WriteBlock::Unreadable),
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
        match fs_util::retry_sharing_violation(|| std::fs::read_to_string(&path)) {
            Ok(text) => match serde_json::from_str::<Self>(&text) {
                Ok(disk) => {
                    self.bookmarks = disk.bookmarks;
                    self.write_block = None;
                }
                Err(e) => {
                    log::warn!(
                        "reloading locations from {} failed ({e}); keeping file intact and blocking writes",
                        path.display()
                    );
                    self.write_block = Some(WriteBlock::Unreadable);
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.bookmarks.clear();
                self.write_block = None;
            }
            Err(e) => {
                log::warn!(
                    "reloading locations from {} failed ({e}); keeping file intact and blocking writes",
                    path.display()
                );
                self.write_block = Some(WriteBlock::Unreadable);
            }
        }
    }

    fn sync_legacy_webdav(&mut self, incoming: Option<&mut MediaUri>) {
        let Some(path) = self.refresh_path() else {
            return;
        };
        let Ok(text) = fs_util::retry_sharing_violation(|| std::fs::read_to_string(&path)) else {
            return;
        };
        let Ok(disk) = serde_json::from_str::<Self>(&text) else {
            return;
        };
        let mut remapped = BTreeMap::new();
        for local in &mut self.bookmarks {
            let Some(on_disk) = disk.bookmarks.iter().find(|b| b.id == local.id) else {
                continue;
            };
            if let (
                MediaUri::Plugin {
                    plugin_id: lp,
                    source_id: ls,
                    entry_id: le,
                },
                MediaUri::Plugin {
                    plugin_id: dp,
                    source_id: ds,
                    entry_id: de,
                },
            ) = (&mut local.uri, &on_disk.uri)
            {
                webdav::reconcile_migrated_source(lp, ls, le, dp, ds, de, &mut remapped);
            }
        }
        if let Some(MediaUri::Plugin {
            plugin_id,
            source_id,
            ..
        }) = incoming
        {
            webdav::apply_remapped_source(plugin_id, source_id, &remapped);
        }
    }

    pub fn is_write_blocked(&self) -> bool {
        self.write_block.is_some()
    }

    /// Protect a disk file after a restore conflict or incomplete rollback.
    pub fn block_writes(&mut self) {
        self.write_block = Some(WriteBlock::RestoreConflict);
    }

    pub fn has_restore_conflict(&self) -> bool {
        self.write_block == Some(WriteBlock::RestoreConflict)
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
        let next = Self {
            bookmarks,
            backing_path: self.backing_path.clone(),
            write_block: None,
        };
        if let Some(path) = next.persistence_path()
            && let Err(err) = next.save_to(&path)
        {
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
        fs_util::atomic_write(path, self.to_persisted_json(None)?)
    }

    /// Validate a restore's original file with the same parser used at startup.
    pub fn to_persisted_json(&self, original: Option<&str>) -> std::io::Result<String> {
        if let Some(text) = original {
            serde_json::from_str::<Self>(text)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        }
        serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    pub fn add_bookmark(&mut self, mut bookmark: PinnedBookmark) {
        self.sync_legacy_webdav(Some(&mut bookmark.uri));
        if let Some(existing) = self.bookmarks.iter_mut().find(|b| {
            b.id == bookmark.id || (b.uri == bookmark.uri && b.folder_id == bookmark.folder_id)
        }) {
            *existing = bookmark;
        } else {
            self.bookmarks.push(bookmark);
        }
        self.save();
    }

    pub fn remove_bookmark(&mut self, id: &str) -> bool {
        self.sync_legacy_webdav(None);
        let before = self.bookmarks.len();
        self.bookmarks.retain(|b| b.id != id);
        let changed = self.bookmarks.len() != before;
        if changed {
            self.save();
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::{LocationStore, MediaUri, PinnedBookmark};

    #[test]
    fn location_store_load_from_roundtrips_and_upgrades_legacy_webdav_bookmarks() {
        let dir = crate::test_util::TestDir::new("loc-store");
        let file = dir.join("locations.json");

        // Legacy locations.json containing `webdav://` string URI and retired `webdav_connections`.
        std::fs::write(
            &file,
            r#"{
                "bookmarks": [
                    { "id": "bm-1", "name": "NAS Movies", "uri": "webdav://home-nas/Movies" }
                ],
                "webdav_connections": [
                    { "id": "home-nas", "name": "Home", "endpoint": "https://nas.example.com" }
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

        store.add_bookmark(PinnedBookmark {
            id: "bm-2".into(),
            name: "Cloud Anime".into(),
            uri: MediaUri::Plugin {
                plugin_id: "acme.cloud".into(),
                source_id: "drive".into(),
                entry_id: "root".into(),
            },
            folder_id: Some("folder-42".into()),
        });

        let reloaded = LocationStore::load_from(&file);
        assert_eq!(reloaded.bookmarks.len(), 2);
        assert_eq!(
            reloaded.bookmarks[1].folder_id.as_deref(),
            Some("folder-42")
        );

        let mut reloaded = reloaded;
        assert!(reloaded.remove_bookmark("bm-1"));
        assert_eq!(LocationStore::load_from(&file).bookmarks.len(), 1);
    }

    #[test]
    fn location_store_reload_and_mutations_preserve_background_webdav_migration() {
        let dir = crate::test_util::TestDir::new("loc-store-webdav-sync");
        let file = dir.join("locations.json");
        let legacy_id = "legacy-overlong-webdav-server-identifier-exceeding-48-bytes";
        let migrated_id = "v1-0123456789abcdef0123456789abcdef";

        std::fs::write(
            &file,
            serde_json::json!({
                "bookmarks": [
                    {
                        "id": "bm-dav",
                        "name": "Legacy NAS",
                        "uri": format!("iris-plugin://iris.webdav/{legacy_id}/%2FMovies")
                    },
                    {
                        "id": "bm-local",
                        "name": "Local",
                        "uri": MediaUri::from(dir.join("local"))
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let mut window_store = LocationStore::load_from(&file);
        let mut window_store_dav_pin = LocationStore::load_from(&file);
        let mut window_store_remove = LocationStore::load_from(&file);

        // Simulate background Bootstrap::scan rewriting locations.json on disk.
        let mut disk_migrated = LocationStore::load_from(&file);
        disk_migrated.bookmarks[0].uri = MediaUri::Plugin {
            plugin_id: "iris.webdav".into(),
            source_id: migrated_id.into(),
            entry_id: "/Movies".into(),
        };
        disk_migrated.save_to(&file).unwrap();

        // 1. Adding a bookmark before UI reload must not clobber the migrated WebDAV source_id.
        window_store.add_bookmark(PinnedBookmark {
            id: "bm-extra".into(),
            name: "Extra".into(),
            uri: MediaUri::Plugin {
                plugin_id: "acme.cloud".into(),
                source_id: "main".into(),
                entry_id: "root".into(),
            },
            folder_id: None,
        });
        let after_add = LocationStore::load_from(&file);
        assert_eq!(after_add.bookmarks.len(), 3);
        assert_eq!(
            after_add.bookmarks[0].uri,
            MediaUri::Plugin {
                plugin_id: "iris.webdav".into(),
                source_id: migrated_id.into(),
                entry_id: "/Movies".into(),
            }
        );

        // 1b. Pinning another folder on the same pre-reload WebDAV connection aligns its source_id.
        window_store_dav_pin.add_bookmark(PinnedBookmark {
            id: "bm-dav-2".into(),
            name: "Legacy NAS Shows".into(),
            uri: MediaUri::Plugin {
                plugin_id: "iris.webdav".into(),
                source_id: legacy_id.into(),
                entry_id: "/Shows".into(),
            },
            folder_id: Some("/Shows".into()),
        });
        let after_dav_pin = LocationStore::load_from(&file);
        assert_eq!(
            after_dav_pin
                .bookmarks
                .iter()
                .find(|b| b.id == "bm-dav-2")
                .map(|b| &b.uri),
            Some(&MediaUri::Plugin {
                plugin_id: "iris.webdav".into(),
                source_id: migrated_id.into(),
                entry_id: "/Shows".into(),
            })
        );

        // 2. Reloading refreshes bookmarks while preserving backing_path for future saves.
        window_store_remove.reload();
        assert_eq!(window_store_remove.bookmarks.len(), 3);
        assert!(window_store_remove.remove_bookmark("bm-local"));
        let after_remove = LocationStore::load_from(&file);
        assert_eq!(after_remove.bookmarks.len(), 2);
        assert_eq!(
            after_remove.bookmarks[0].uri,
            MediaUri::Plugin {
                plugin_id: "iris.webdav".into(),
                source_id: migrated_id.into(),
                entry_id: "/Movies".into(),
            }
        );
    }

    #[test]
    fn corrupt_locations_file_blocks_writes_instead_of_overwriting() {
        let dir = crate::test_util::TestDir::new("loc-store-corrupt");
        let file = dir.join("locations.json");
        let corrupt = r#"{ "bookmarks": [ broken json "#;
        std::fs::write(&file, corrupt).unwrap();

        let mut store = LocationStore::load_from(&file);
        assert!(store.bookmarks.is_empty());
        store.add_bookmark(PinnedBookmark {
            id: "bm-new".into(),
            name: "Should Not Clobber".into(),
            uri: MediaUri::from(dir.join("local")),
            folder_id: None,
        });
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
        assert_eq!(store.bookmarks.len(), 1);
        assert_eq!(store.bookmarks[0].id, "bm-new");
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
        store.add_bookmark(PinnedBookmark {
            id: "keep".into(),
            name: "Keep".into(),
            uri: MediaUri::from(dir.join("local")),
            folder_id: None,
        });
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
        store.add_bookmark(original.clone());
        assert_eq!(store.bookmarks, vec![original.clone()]);

        // Replace backing file with a directory so atomic_write fails with an I/O error.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir_all(&file).unwrap();

        let replacement = vec![PinnedBookmark {
            id: "bm-new".into(),
            name: "Should Not Commit".into(),
            uri: MediaUri::from(dir.join("new")),
            folder_id: None,
        }];
        let err = store
            .replace_bookmarks(replacement)
            .expect_err("unwritable locations.json target must fail closed");
        assert_ne!(err.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(store.bookmarks, vec![original]);
    }
}
