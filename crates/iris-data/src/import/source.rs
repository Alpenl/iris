//! The frozen application takes exclusive locks for its lifetime and for
//! restore/save. Share existing locks only while reading or publishing.
//! Creating a missing lock would itself change the selected profile.
use super::ImportError::{self, Busy, InvalidSource, SourceChanged, Unavailable, Unfinished};
use crate::profile::{LEGACY_JOURNALS, LEGACY_LOCKS, LEGACY_SETTINGS, single_file};
use iris_base::fs_util::{self, FileStamp};
use std::{
    fs::{File, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
};

const MAX_BYTES: usize = 2 << 20;

#[derive(PartialEq, Eq)]
pub(super) struct Version {
    pub root: PathBuf,
    pub settings: FileStamp,
    locks: [FileStamp; 2],
}

pub(super) struct Snapshot {
    pub version: Version,
    pub bytes: Vec<u8>,
    _locks: [File; 2],
}

fn directory(selected: &Path) -> Result<PathBuf, ImportError> {
    if !selected.is_absolute() {
        return Err(Unavailable);
    }
    let meta = selected.symlink_metadata().map_err(|_| Unavailable)?;
    if !meta.is_dir() || fs_util::is_symlink_or_reparse(&meta) {
        return Err(Unavailable);
    }
    selected.canonicalize().map_err(|_| Unavailable)
}

fn check_journals(root: &Path) -> Result<(), ImportError> {
    for name in LEGACY_JOURNALS {
        match root.join(name).symlink_metadata() {
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Ok(_) => return Err(Unfinished),
            Err(_) => return Err(Unavailable),
        }
    }
    Ok(())
}

fn open(path: &Path) -> Result<(File, FileStamp), ImportError> {
    single_file(path)
        .map_err(|_| Unavailable)?
        .ok_or(Unavailable)?;
    fs_util::open_stamped_file(path)
        .map_err(|_| Unavailable)?
        .ok_or(Unavailable)
}

fn share(path: &Path) -> Result<(File, FileStamp), ImportError> {
    let (file, stamp) = open(path)?;
    if !stamp.is_empty() {
        return Err(Unavailable);
    }
    file.try_lock_shared().map_err(|err| match err {
        TryLockError::WouldBlock => Busy,
        TryLockError::Error(_) => Unavailable,
    })?;
    Ok((file, stamp))
}

impl Snapshot {
    pub fn read(selected: &Path, target: &Path) -> Result<Self, ImportError> {
        let root = directory(selected)?;
        if root.starts_with(target) || target.starts_with(&root) {
            return Err(Unavailable);
        }
        let (instance, first) = share(&root.join(LEGACY_LOCKS[0]))?;
        let (restore, second) = share(&root.join(LEGACY_LOCKS[1]))?;
        check_journals(&root)?;
        let (file, settings) = open(&root.join(LEGACY_SETTINGS))?;
        let bytes = fs_util::read_file_bounded(&file, MAX_BYTES).map_err(|e| {
            if e.kind() == ErrorKind::InvalidData {
                InvalidSource
            } else {
                Unavailable
            }
        })?;
        let snapshot = Self {
            version: Version {
                root,
                settings,
                locks: [first, second],
            },
            bytes,
            _locks: [instance, restore],
        };
        snapshot.verify()?;
        Ok(snapshot)
    }

    pub fn verify(&self) -> Result<(), ImportError> {
        let version = &self.version;
        if directory(&version.root)? != version.root {
            return Err(SourceChanged);
        }
        check_journals(&version.root)?;
        for (name, stamp) in LEGACY_LOCKS.iter().zip(&version.locks) {
            FileStamp::verify(&version.root.join(name), Some(stamp)).map_err(|_| SourceChanged)?;
        }
        // Include unrecognized values when checking for edits, but never
        // expose them to the preview or persist them in Next.
        let path = version.root.join(LEGACY_SETTINGS);
        let (file, stamp) = open(&path)?;
        if stamp != version.settings
            || !fs_util::file_matches_bytes(file, &self.bytes).map_err(|_| SourceChanged)?
        {
            return Err(SourceChanged);
        }
        FileStamp::verify(&path, Some(&stamp)).map_err(|_| SourceChanged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn verification_holds_both_locks_and_detects_a_writer_that_ignores_them() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("source");
        fs::create_dir(&root).unwrap();
        for lock in LEGACY_LOCKS {
            fs::write(root.join(lock), []).unwrap();
        }
        let path = root.join(LEGACY_SETTINGS);
        fs::write(&path, b"seek_step=2\n").unwrap();
        let snapshot = Snapshot::read(&root, &temp.path().join("target")).unwrap();
        for lock in LEGACY_LOCKS {
            let other = File::options()
                .write(true)
                .read(true)
                .open(root.join(lock))
                .unwrap();
            assert!(matches!(other.try_lock(), Err(TryLockError::WouldBlock)));
        }
        fs::write(&path, b"seek_step=3\n").unwrap();
        assert_eq!(snapshot.verify(), Err(SourceChanged));
        assert_eq!(fs::read(path).unwrap(), b"seek_step=3\n");
    }
}
