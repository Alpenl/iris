//! Exact local parent-directory preferences. Keep paths in the profile, never in a media folder.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::Store;
use crate::{bounded_json, fs_util};

pub(super) const LIMIT: usize = 1024 * 1024;

/// Independent fixed lengths in seconds. Zero disables that end of the video.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FolderSkip {
    pub intro_seconds: u16,
    pub outro_seconds: u16,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Preferences {
    version: u8,
    folders: BTreeMap<String, FolderSkip>,
}

fn key(folder: &Path) -> io::Result<&str> {
    folder
        .to_str()
        .filter(|s| folder.is_absolute() && !s.contains('\0'))
        .ok_or(io::ErrorKind::InvalidInput.into())
}

pub(super) fn validate_persisted_bytes(bytes: &[u8]) -> Result<(), String> {
    let prefs: Preferences = bounded_json::decode(bytes, LIMIT).map_err(|e| e.to_string())?;
    if prefs.version != 1 || prefs.folders.keys().any(|k| key(Path::new(k)).is_err()) {
        return Err("invalid folder-skips.json schema".into());
    }
    Ok(())
}

impl Preferences {
    fn read(path: &Path) -> io::Result<(Self, Option<fs_util::FileStamp>)> {
        let Some((bytes, original)) = fs_util::read_stamped_file_bounded(path, LIMIT)? else {
            return Ok((
                Self {
                    version: 1,
                    folders: BTreeMap::new(),
                },
                None,
            ));
        };
        let prefs: Self = bounded_json::decode(&bytes, LIMIT).map_err(io::Error::other)?;
        if prefs.version != 1 || prefs.folders.keys().any(|k| key(Path::new(k)).is_err()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok((prefs, Some(original)))
    }

    fn get(&self, folder: &str) -> FolderSkip {
        self.folders.get(folder).copied().unwrap_or_default()
    }
}

impl Store {
    fn folder_skip_path(&self) -> io::Result<PathBuf> {
        self.backing_dir()
            .map(|d| d.join("folder-skips.json"))
            .ok_or(io::ErrorKind::NotFound.into())
    }

    pub fn folder_skip(&self, folder: &Path) -> io::Result<FolderSkip> {
        let (prefs, _) = Preferences::read(&self.folder_skip_path()?)?;
        Ok(prefs.get(key(folder)?))
    }

    /// Merge a single edit under the profile lock. A stale window cannot replace a newer edit
    /// for this folder or discard another folder's preferences.
    pub fn save_folder_skip(
        &self,
        folder: &Path,
        expected: FolderSkip,
        next: FolderSkip,
    ) -> io::Result<()> {
        if self.playback_progress_suppressed() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let folder = key(folder)?;
        let path = self.folder_skip_path()?;
        let _lock = fs_util::lock_file(&path.with_extension("lock"))?;
        let (mut prefs, original) = Preferences::read(&path)?;
        if prefs.get(folder) != expected {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        if next == expected {
            return fs_util::FileStamp::verify(&path, original.as_ref());
        }
        if next == FolderSkip::default() {
            prefs.folders.remove(folder);
        } else {
            prefs.folders.insert(folder.to_owned(), next);
        }
        let bytes = bounded_json::encode(&prefs, LIMIT).map_err(io::Error::other)?;
        crate::profile_restore::guard_store_write(&path)?;
        fs_util::atomic_write_private_at(&path, bytes, original.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestDir;

    #[test]
    fn folder_skip_exact_profile_keys_merge_and_clear_without_touching_media() {
        let base = TestDir::new("folder-skip");
        let profile = base.join("profile");
        let a = base.join("Series 甲");
        let b = a.join("Bonus");
        std::fs::create_dir_all(&b).unwrap();
        let store = Store::load_from_dir(&profile);
        let peer = Store::load_from_dir(&profile);
        let zero = FolderSkip::default();
        let skip = FolderSkip {
            intro_seconds: 72,
            outro_seconds: 91,
        };
        assert_eq!(store.folder_skip(&a).unwrap(), zero);
        store.save_folder_skip(&a, zero, skip).unwrap();
        assert_eq!(peer.folder_skip(&a).unwrap(), skip);
        assert_eq!(peer.folder_skip(&b).unwrap(), zero);
        peer.save_folder_skip(&b, zero, skip).unwrap();
        assert!(peer.save_folder_skip(&a, zero, zero).is_err());
        store.save_folder_skip(&a, skip, zero).unwrap();
        let reopened = Store::load_from_dir(&profile);
        assert_eq!(reopened.folder_skip(&a).unwrap(), zero);
        assert_eq!(reopened.folder_skip(&b).unwrap(), skip);
        assert_eq!(a.read_dir().unwrap().count(), 1);
        assert_eq!(b.read_dir().unwrap().count(), 0);
        assert_eq!(
            Store::load_from_dir(&base.join("other"))
                .folder_skip(&b)
                .unwrap(),
            zero
        );
    }

    #[test]
    fn folder_skip_refuses_to_overwrite_unreadable_or_unknown_field_files() {
        let base = TestDir::new("folder-skip-invalid");
        let store = Store::load_from_dir(&base);
        let path = base.join("folder-skips.json");
        let folder = base.join("show");
        let key = folder.to_str().unwrap();
        let valid = serde_json::json!({"version": 1, "folders": {
            key: {"intro_seconds": 5, "outro_seconds": 15}
        }});
        let skip = FolderSkip {
            intro_seconds: 5,
            outro_seconds: 15,
        };
        for damaged in [
            String::from("{"),
            serde_json::json!({"version": 1, "unknown": [1], "folders": {}}).to_string(),
            serde_json::json!({"version": 1, "folders": {
                key: {"intro_seconds": 5, "outro_seconds": 15, "extra": true}
            }})
            .to_string(),
            valid.to_string().replace("\"version\":1", "\"version\":2"),
            valid
                .to_string()
                .replace("\"version\":1", "\"version\":1,\"version\":1"),
            valid
                .to_string()
                .replace("\"outro_seconds\":15", "\"outro_seconds\":-1"),
            " ".repeat(LIMIT + 1),
        ] {
            std::fs::write(&path, &damaged).unwrap();
            assert!(store.folder_skip(&folder).is_err(), "{damaged}");
            assert!(
                store
                    .save_folder_skip(&folder, FolderSkip::default(), skip)
                    .is_err(),
                "{damaged}"
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), damaged);
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(store.folder_skip(&folder).is_err());
        assert!(
            store
                .save_folder_skip(&folder, FolderSkip::default(), skip)
                .is_err()
        );
        assert!(path.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn folder_skip_rejects_symlink_without_following_target() {
        let dir = TestDir::new("folder-skip-symlink");
        let target = dir.join("target.json");
        let path = dir.join("folder-skips.json");
        let folder = dir.join("show");
        std::fs::write(&target, b"{}").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();

        let store = Store::load_from_dir(&dir);
        assert!(store.folder_skip(&folder).is_err());
        assert!(
            store
                .save_folder_skip(
                    &folder,
                    FolderSkip::default(),
                    FolderSkip {
                        intro_seconds: 5,
                        outro_seconds: 10,
                    }
                )
                .is_err()
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"{}");
    }
}
