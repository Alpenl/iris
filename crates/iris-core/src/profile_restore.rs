//! A restore replaces several profile files. Keep normal saves (including
//! shutdown) out until it commits or recovers.
//! Lock a stable sibling, since the data files themselves are replaced by rename.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{bounded_json, fs_util};

mod paths;
pub(crate) use paths::{CREDENTIAL_INDEX, overlaps_override, protected_export};
pub use paths::{
    PORTABLE_IMPORT_STATE_FILE, PortableProfileFile, STARTUP_HEALTH_FILE_NAME,
    destinations_overlap, reserved_destination, same_destination,
};

const PORTABLE_JOURNAL: &str = ".iris-portable-import";
const JOURNAL: &str = ".iris-profile-restore";
const LOCK: &str = ".iris-profile-restore.lock";

pub fn journal_path(profile_file: &Path) -> PathBuf {
    profile_file.with_file_name(JOURNAL)
}

pub(crate) fn portable_journal_path(profile_file: &Path) -> PathBuf {
    profile_file.with_file_name(PORTABLE_JOURNAL)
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
        Err(_)
            if paths::conflicts_with_parent(&path, profile_file, true)?
                || overlaps_override(&path, LOCK)? =>
        {
            return Err(invalid());
        }
        _ => {}
    }
    fs_util::lock_file(&path)
}

/// Lock each additional directory once, in a stable order, while holding
/// the lock for the profile that owns the transaction.
pub fn lock_overrides<'a>(
    profile: &Path,
    files: impl IntoIterator<Item = &'a Path>,
) -> io::Result<Vec<File>> {
    let primary = profile.parent().ok_or_else(invalid)?;
    let files: Vec<_> = files.into_iter().collect();
    paths::check_parents(profile, &files)?;
    let mut dirs = std::collections::BTreeSet::new();
    for file in files {
        let dir = file.parent().ok_or_else(invalid)?;
        if dir != primary {
            fs_util::create_parent(file)?;
            dirs.insert(paths::parent(file)?);
        }
    }
    if !dirs.is_empty() {
        dirs.remove(&paths::parent(profile)?);
    }
    dirs.into_iter().map(|dir| lock(&dir.join(LOCK))).collect()
}

fn overridden_profile_settings(path: &Path) -> Option<PathBuf> {
    [PortableProfileFile::Keymap, PortableProfileFile::Presets]
        .into_iter()
        .any(|file| file.override_path().as_deref() == Some(path))
        .then(fs_util::settings_path)
        .flatten()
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

pub(crate) fn guard_save(path: &Path, owner: &str) -> io::Result<(File, Vec<File>)> {
    let profile = overridden_profile_settings(path);
    let profile = profile.as_deref().unwrap_or(path);
    if reserved_destination(profile, path, owner)? || overlaps_override(path, owner)? {
        return Err(invalid());
    }
    let guard = lock(profile)?;
    let overrides = if profile.parent() == path.parent() {
        Vec::new()
    } else {
        lock_overrides(profile, [path])?
    };
    if pending(profile)? || (profile.parent() != path.parent() && pending(path)?) {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "profile restore has not completed",
        ));
    }
    Ok((guard, overrides))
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

/// A live transaction preserves both the original bytes and the identity
/// observed on the handle that supplied them. Only bytes enter the journal.
pub type Original = (Vec<u8>, fs_util::FileStamp);

pub fn require_original(path: &Path, limit: usize, original: Option<&Original>) -> io::Result<()> {
    require_current(path, limit, original.map(|(bytes, _)| bytes.as_slice()))
        .map_err(|_| invalid())?;
    // The path can change while we read the old handle's bytes.
    fs_util::FileStamp::verify(path, original.map(|(_, stamp)| stamp)).map_err(|_| invalid())
}

/// Retry-safe undo. An external edit cannot be mistaken for installed bytes.
/// The callback lets the backup interruption tests pause at the rename boundary.
pub fn revert(
    path: &Path,
    limit: usize,
    original: Option<&[u8]>,
    installed: [u8; 32],
    published: Option<File>,
    mut before_replace: impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    let published = published.map(|file| fs_util::FileStamp::published(path, file));
    let current = fs_util::read_stamped_file_bounded(path, limit)?;
    if current.as_ref().map(|(bytes, _)| bytes.as_slice()) == original {
        return Ok(());
    }
    let Some((bytes, stamp)) = &current else {
        return Err(invalid());
    };
    if checksum(bytes) != installed
        || published
            .transpose()?
            .as_ref()
            .is_some_and(|owned| owned != stamp)
    {
        return Err(invalid());
    }
    let mut recheck = || {
        before_replace()?;
        require_original(path, limit, current.as_ref())
    };
    match original {
        Some(bytes) => fs_util::atomic_write_private_checked(path, bytes, recheck).map(drop),
        None => fs_util::retry_sharing_violation(|| {
            recheck()?;
            fs::remove_file(path)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestDir;

    #[test]
    fn undo_never_removes_or_overwrites_an_equal_replacement() {
        let dir = TestDir::new("rollback-replacement");
        let path = dir.join("settings.conf");
        let installed = b"seek_step = 12\n";
        for original in [None, Some(b"seek_step = 15\n".as_slice())] {
            for during_undo in [false, true] {
                let published =
                    fs_util::atomic_write_private_checked(&path, installed, || Ok(())).unwrap();
                if !during_undo {
                    fs_util::atomic_write(&path, installed).unwrap();
                }
                let result = revert(
                    &path,
                    128,
                    original,
                    checksum(installed),
                    Some(published),
                    || {
                        if during_undo {
                            fs_util::atomic_write(&path, installed)?;
                        }
                        Ok(())
                    },
                );
                assert!(result.is_err());
                assert_eq!(fs::read(&path).unwrap(), installed);
            }
        }
    }

    #[test]
    fn locks_validate_every_directory_before_creating_the_first() {
        let dir = TestDir::new("profile-lock-parents");
        assert!(lock(&dir.join("queue.json/../settings.conf")).is_err());
        assert!(!dir.join("queue.json").exists());
        let profile = dir.join("settings.conf");
        let _guard = lock(&profile).unwrap();
        let first = dir.join("new/keys");
        for name in [
            "queue.json/sets",
            "queue.json/../sets",
            "new/keys/sets",
            "new/.iris-profile-restore/sets",
            "new/.iris-profile-restore.lock",
        ] {
            let result = lock_overrides(&profile, [first.as_path(), &dir.join(name)]);
            assert_eq!(
                result.unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "{name}"
            );
            assert!(!dir.join("new").exists() && !dir.join("queue.json").exists());
        }
        let other = dir.join("elsewhere/queue.json/keys");
        let locks = lock_overrides(&profile, [first.as_path(), &other]).unwrap();
        assert_eq!(locks.len(), 2);
    }
}
