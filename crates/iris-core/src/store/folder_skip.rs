//! Exact local parent-directory preferences. Keep paths in the profile, never in a media folder.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Store;
use crate::{bounded_json, fs_util};

const LIMIT: usize = 1024 * 1024;

/// Independent fixed lengths in seconds. Zero disables that end of the video.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct FolderSkip {
    pub intro_seconds: u16,
    pub outro_seconds: u16,
}

#[derive(Default, Deserialize, Serialize)]
struct Entry {
    #[serde(flatten)]
    skip: FolderSkip,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

#[derive(Deserialize, Serialize)]
struct Preferences {
    version: u8,
    folders: BTreeMap<String, Entry>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

fn key(folder: &Path) -> io::Result<&str> {
    folder
        .to_str()
        .filter(|s| folder.is_absolute() && !s.contains('\0'))
        .ok_or(io::ErrorKind::InvalidInput.into())
}

impl Preferences {
    fn read(path: &Path) -> io::Result<Self> {
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    version: 1,
                    folders: BTreeMap::new(),
                    extra: BTreeMap::new(),
                });
            }
            Ok(m) if !m.is_file() || m.len() > LIMIT as u64 => {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut bytes)?;
        let prefs: Self = bounded_json::decode(&bytes, LIMIT).map_err(io::Error::other)?;
        if prefs.version != 1 || prefs.folders.keys().any(|k| key(Path::new(k)).is_err()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(prefs)
    }

    fn get(&self, folder: &str) -> FolderSkip {
        self.folders.get(folder).map(|v| v.skip).unwrap_or_default()
    }
}

impl Store {
    fn folder_skip_path(&self) -> io::Result<PathBuf> {
        self.backing_dir()
            .map(|d| d.join("folder-skips.json"))
            .ok_or(io::ErrorKind::NotFound.into())
    }

    pub fn folder_skip(&self, folder: &Path) -> io::Result<FolderSkip> {
        Ok(Preferences::read(&self.folder_skip_path()?)?.get(key(folder)?))
    }

    /// Merge a single edit under the profile lock. A stale window cannot replace a newer edit
    /// for this folder, or discard another folder's preferences or future fields.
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
        let mut prefs = Preferences::read(&path)?;
        if prefs.get(folder) != expected {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        if next == expected {
            return Ok(());
        }
        let entry = prefs.folders.entry(folder.to_owned()).or_default();
        entry.skip = next;
        if next == FolderSkip::default() && entry.extra.is_empty() {
            prefs.folders.remove(folder);
        }
        let bytes = bounded_json::encode(&prefs, LIMIT).map_err(io::Error::other)?;
        fs_util::atomic_write_private(&path, bytes)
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
    fn folder_skip_preserves_future_fields_and_refuses_to_overwrite_unreadable_files() {
        let base = TestDir::new("folder-skip-invalid");
        let store = Store::load_from_dir(&base);
        let path = base.join("folder-skips.json");
        let folder = base.join("show");
        let key = folder.to_str().unwrap();
        let fixture = serde_json::json!({"version": 1, "future": [1], "folders": {
            key: {"intro_seconds": 5, "outro_seconds": 15, "extension": {"enabled": true}}
        }});
        std::fs::write(&path, fixture.to_string()).unwrap();
        let old = store.folder_skip(&folder).unwrap();
        store
            .save_folder_skip(&folder, old, FolderSkip::default())
            .unwrap();
        let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["future"], fixture["future"]);
        assert_eq!(saved["folders"][key]["extension"]["enabled"], true);
        assert_eq!(saved["folders"][key]["intro_seconds"], 0);
        for damaged in [
            String::from("{"),
            fixture
                .to_string()
                .replace("\"version\":1", "\"version\":2"),
            fixture
                .to_string()
                .replace("\"version\":1", "\"version\":1,\"version\":1"),
            fixture
                .to_string()
                .replace("\"outro_seconds\":15", "\"outro_seconds\":-1"),
            " ".repeat(LIMIT + 1),
        ] {
            std::fs::write(&path, &damaged).unwrap();
            assert!(store.folder_skip(&folder).is_err());
            assert!(
                store
                    .save_folder_skip(&folder, FolderSkip::default(), old)
                    .is_err()
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), damaged);
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(store.folder_skip(&folder).is_err());
        assert!(
            store
                .save_folder_skip(&folder, FolderSkip::default(), old)
                .is_err()
        );
        assert!(path.is_dir());
    }
}
