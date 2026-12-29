//! The frozen application takes exclusive locks for its lifetime and for
//! restore/save. Share existing locks only while reading or publishing.
//! Creating a missing lock would itself change the selected profile.
use super::ImportError::{self, Busy, InvalidSource, SourceChanged, Unavailable, Unfinished};
use crate::profile::{LEGACY_JOURNALS, LEGACY_LOCKS, LEGACY_SETTINGS, ProfileLock, single_file};
use iris_base::fs_util::{self, FileStamp};
use std::{
    fs::{File, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
};

const MAX_BYTES: usize = 2 << 20;

#[derive(PartialEq, Eq)]
pub(super) struct Identity {
    pub root: PathBuf,
    locks: [FileStamp; 2],
}

#[derive(PartialEq, Eq)]
pub(super) struct Version {
    pub identity: Identity,
    pub file: FileStamp,
    name: &'static str,
    store_lock: Option<(&'static str, FileStamp)>,
}

pub(super) struct Snapshot {
    pub version: Version,
    pub bytes: Vec<u8>,
    _locks: [ProfileLock; 2],
    _store: Option<ProfileLock>,
}

pub(super) fn directory(selected: &Path) -> Result<PathBuf, ImportError> {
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

pub(super) fn share(path: &Path) -> Result<(ProfileLock, FileStamp), ImportError> {
    let (file, stamp) = open(path)?;
    if !stamp.is_empty() {
        return Err(Unavailable);
    }
    file.try_lock_shared().map_err(|err| match err {
        TryLockError::WouldBlock => Busy,
        TryLockError::Error(_) => Unavailable,
    })?;
    Ok((ProfileLock(file), stamp))
}

impl Identity {
    pub fn acquire(
        selected: &Path,
        target: &Path,
    ) -> Result<(Self, [ProfileLock; 2]), ImportError> {
        let root = directory(selected)?;
        if root.starts_with(target) || target.starts_with(&root) {
            return Err(Unavailable);
        }
        let (instance, first) = share(&root.join(LEGACY_LOCKS[0]))?;
        let (restore, second) = share(&root.join(LEGACY_LOCKS[1]))?;
        let source = Self {
            root,
            locks: [first, second],
        };
        source.verify()?;
        Ok((source, [instance, restore]))
    }

    pub fn verify(&self) -> Result<(), ImportError> {
        if directory(&self.root)? != self.root {
            return Err(SourceChanged);
        }
        check_journals(&self.root)?;
        for (name, stamp) in LEGACY_LOCKS.iter().zip(&self.locks) {
            let path = self.root.join(name);
            single_file(&path)
                .map_err(|_| SourceChanged)?
                .ok_or(SourceChanged)?;
            FileStamp::verify(&path, Some(stamp)).map_err(|_| SourceChanged)?;
        }
        Ok(())
    }
}

impl Snapshot {
    pub fn read(selected: &Path, target: &Path) -> Result<Self, ImportError> {
        Self::read_file(selected, target, LEGACY_SETTINGS, None, MAX_BYTES)
    }

    pub(super) fn read_file(
        selected: &Path,
        target: &Path,
        name: &'static str,
        lock: Option<&'static str>,
        limit: usize,
    ) -> Result<Self, ImportError> {
        let (source, locks) = Identity::acquire(selected, target)?;
        let (guard, store_lock) = if let Some(lock) = lock {
            let (guard, stamp) = share(&source.root.join(lock))?;
            (Some(guard), Some((lock, stamp)))
        } else {
            (None, None)
        };
        let (file, stamp) = open(&source.root.join(name))?;
        let bytes = fs_util::read_file_bounded(&file, limit).map_err(|e| {
            if e.kind() == ErrorKind::InvalidData {
                InvalidSource
            } else {
                Unavailable
            }
        })?;
        let snapshot = Self {
            version: Version {
                identity: source,
                file: stamp,
                name,
                store_lock,
            },
            bytes,
            _locks: locks,
            _store: guard,
        };
        snapshot.verify()?;
        Ok(snapshot)
    }

    pub fn verify(&self) -> Result<(), ImportError> {
        let version = &self.version;
        version.identity.verify()?;
        if let Some((lock, stamp)) = &version.store_lock {
            let path = version.identity.root.join(lock);
            single_file(&path)
                .map_err(|_| SourceChanged)?
                .ok_or(SourceChanged)?;
            FileStamp::verify(&path, Some(stamp)).map_err(|_| SourceChanged)?;
        }
        // Include unrecognized values when checking for edits, but never
        // expose them to the preview or persist them in Next.
        let path = version.identity.root.join(version.name);
        let (file, stamp) = open(&path)?;
        if stamp != version.file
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

    #[cfg(unix)]
    #[test]
    fn inherited_descriptor_does_not_extend_an_import_reader() {
        let room = tempfile::tempdir().unwrap();
        let path = room.path().join("records.lock");
        fs::write(&path, []).unwrap();
        let (first, _) = share(&path).unwrap();
        let (second, _) = share(&path).unwrap();
        // A fork before exec duplicates the first reader's file description.
        let inherited = first.0.try_clone().unwrap();
        let writer = File::options().read(true).write(true).open(&path).unwrap();
        drop(first);
        assert!(matches!(writer.try_lock(), Err(TryLockError::WouldBlock)));
        drop(second);
        writer.try_lock().unwrap();
        drop(inherited);
        assert_eq!(share(&path).err(), Some(Busy));
    }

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
