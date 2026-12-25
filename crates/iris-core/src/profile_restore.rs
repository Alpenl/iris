//! A restore replaces several profile files. Keep normal saves (including
//! shutdown) out until it commits or recovers.
//! Lock a stable sibling, since the data files themselves are replaced by rename.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{bounded_json, fs_util};

const JOURNAL: &str = ".iris-profile-restore";
const LOCK: &str = ".iris-profile-restore.lock";

pub fn journal_path(profile_file: &Path) -> PathBuf {
    profile_file.with_file_name(JOURNAL)
}

pub(crate) fn portable_journal_path(profile_file: &Path) -> PathBuf {
    profile_file.with_file_name(".iris-portable-import")
}

pub fn pending(profile_file: &Path) -> io::Result<bool> {
    Ok(journal_exists(&journal_path(profile_file))?
        || journal_exists(&portable_journal_path(profile_file))?)
}

pub(crate) struct StoreWriteLock(pub(crate) File);

impl Drop for StoreWriteLock {
    fn drop(&mut self) {
        // On macOS a concurrent posix_spawn can briefly hold a duplicate even
        // with CLOEXEC. Closing our descriptor alone would keep the flock alive
        // and make the next nonblocking refresh skip a completed transaction.
        let _ = self.0.unlock();
    }
}

/// Called while holding each media store's writer lock. Import and recovery
/// acquire the same locks before publishing/removing their journal. Do not take
/// the profile lock here: it precedes those locks and backup does not edit media.
pub(crate) fn guard_store_write(path: &Path) -> io::Result<()> {
    if journal_exists(&portable_journal_path(path))? {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "portable import has not completed",
        ));
    }
    Ok(())
}

pub(crate) fn journal_exists(path: &Path) -> io::Result<bool> {
    match fs_util::retry_sharing_violation(|| fs::symlink_metadata(path)) {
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

fn overridden_profile_settings(path: &Path) -> Option<PathBuf> {
    // Explicit keymap/preset overrides may live outside the settings
    // directory. They still belong to the profile that initiated the restore.
    let overridden = ["IRIS_KEYMAP", "IRIS_PRESETS"]
        .into_iter()
        .any(|key| std::env::var_os(key).as_deref() == Some(path.as_os_str()));
    overridden
        .then(fs_util::data_dir)
        .flatten()
        .map(|dir| dir.join("settings.conf"))
}

/// Fail-closed check used at profile store load time: returns `true` whenever a
/// restore journal is pending (or its existence cannot be safely verified) in
/// either `path`'s directory or the profile root for env-overridden files.
pub(crate) fn is_restore_pending(path: &Path) -> bool {
    if !matches!(pending(path), Ok(false)) {
        return true;
    }
    if let Some(profile) = overridden_profile_settings(path)
        && profile.parent() != path.parent()
        && !matches!(pending(&profile), Ok(false))
    {
        return true;
    }
    false
}

pub(crate) fn guard_save(path: &Path) -> io::Result<File> {
    let profile = overridden_profile_settings(path);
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

// Both operations use fixed arrays, with one slot for each known destination.
// A record contains no filesystem path supplied by the profile.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Journal<T> {
    version: u8,
    sections: T,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub destination: [u8; 32],
    #[serde(deserialize_with = "Option::deserialize")]
    pub original: Option<String>,
    pub installed: [u8; 32],
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

pub fn destination(path: &Path) -> io::Result<[u8; 32]> {
    // Resolve the parent, including symlinks and relative overrides, but never
    // follow a link that has replaced the config itself.
    let mut path = std::path::absolute(path)?;
    let name = path.file_name().ok_or_else(invalid)?.to_owned();
    path.pop();
    let target = path.canonicalize()?.join(name);
    Ok(checksum(target.as_os_str().as_encoded_bytes()))
}

impl Entry {
    pub fn capture(path: &Path, original: Option<&[u8]>, installed: &[u8]) -> io::Result<Self> {
        Ok(Self {
            destination: destination(path)?,
            original: original
                .map(std::str::from_utf8)
                .transpose()
                .map_err(|_| invalid())?
                .map(str::to_owned),
            installed: checksum(installed),
        })
    }
}

pub fn encode_journal(sections: impl Serialize, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = bounded_json::encode(
        &Journal {
            version: 1,
            sections,
        },
        limit.checked_sub(32).ok_or_else(invalid)?,
    )
    .map_err(|_| invalid())?;
    bytes.extend(checksum(&bytes));
    Ok(bytes)
}

pub fn decode_journal<T: serde::de::DeserializeOwned>(bytes: &[u8], limit: usize) -> io::Result<T> {
    let (data, digest) = bytes.split_at(bytes.len().checked_sub(32).ok_or_else(invalid)?);
    if bytes.len() > limit || checksum(data) != digest {
        return Err(invalid());
    }
    let journal: Journal<T> = bounded_json::decode(data, limit).map_err(|_| invalid())?;
    if journal.version != 1 {
        return Err(invalid());
    }
    Ok(journal.sections)
}

/// Remove only the exact record installed by this transaction.
pub fn clear_journal(path: &Path, expected: &[u8]) -> io::Result<()> {
    fs_util::retry_sharing_violation(|| {
        require_current(path, expected.len(), Some(expected))?;
        fs::remove_file(path)
    })
}

pub fn require_current(path: &Path, limit: usize, expected: Option<&[u8]>) -> io::Result<()> {
    if fs_util::read_regular_file_bounded(path, limit)?.as_deref() != expected {
        return Err(invalid());
    }
    Ok(())
}

/// Retry-safe undo. An external edit cannot be mistaken for installed bytes.
/// The callback lets the backup interruption tests pause at the rename boundary.
pub fn revert(
    path: &Path,
    limit: usize,
    original: Option<&[u8]>,
    installed: [u8; 32],
    mut before_replace: impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    let current = fs_util::read_regular_file_bounded(path, limit)?;
    if current.as_deref() == original {
        return Ok(());
    }
    if current.as_deref().map(checksum) != Some(installed) {
        return Err(invalid());
    }
    let mut recheck = || {
        before_replace()?;
        require_current(path, limit, current.as_deref())
    };
    match original {
        Some(bytes) => fs_util::atomic_write_private_checked(path, bytes, recheck),
        None => fs_util::retry_sharing_violation(|| {
            recheck()?;
            fs::remove_file(path)
        }),
    }
}
