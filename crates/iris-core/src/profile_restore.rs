//! A restore replaces several profile files. Keep normal saves (including
//! shutdown and the legacy bookmark migration) out until it commits or recovers.
//! Lock a stable sibling, since the data files themselves are replaced by rename.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use crate::fs_util;

const JOURNAL: &str = ".iris-profile-restore";
const LOCK: &str = ".iris-profile-restore.lock";

pub fn journal_path(profile_file: &Path) -> PathBuf {
    profile_file.with_file_name(JOURNAL)
}

pub fn pending(profile_file: &Path) -> io::Result<bool> {
    match fs_util::retry_sharing_violation(|| fs::symlink_metadata(journal_path(profile_file))) {
        Ok(_) => Ok(true), // Including dangling links and unreadable/corrupt journals.
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

pub fn lock(profile_file: &Path) -> io::Result<File> {
    let path = profile_file.with_file_name(LOCK);
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() => return Err(io::ErrorKind::InvalidData.into()),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    fs_util::lock_file(&path)
}

pub(crate) fn guard_save(path: &Path) -> io::Result<File> {
    // Explicit keymap/preset overrides may live outside the settings
    // directory. They still belong to the profile that initiated the restore.
    let overridden = ["IRIS_KEYMAP", "IRIS_PRESETS"]
        .into_iter()
        .any(|key| std::env::var_os(key).as_deref() == Some(path.as_os_str()));
    let profile = overridden
        .then(fs_util::data_dir)
        .flatten()
        .map(|dir| dir.join("settings.conf"));
    let profile = profile.as_deref().unwrap_or(path);
    let guard = lock(profile)?;
    if pending(profile)? || (profile.parent() != path.parent() && pending(path)?) {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "profile restore has not completed",
        ));
    }
    Ok(guard)
}

/// Used for recovery record integrity, destination binding and installed bytes.
/// A checksum detects corruption, not malicious edits by the profile owner.
pub fn checksum(data: &[u8]) -> [u8; 32] {
    ring::digest::digest(&ring::digest::SHA256, data)
        .as_ref()
        .try_into()
        .expect("SHA-256 digest length")
}
