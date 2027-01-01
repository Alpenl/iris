//! Snapshot the exact user-owned work subtree, including empty directories.
//! All destinations are new. The caller holds the profile quiescence guard.
use super::{Failure, Result, checked_root, private_directory, sync_dir};
use crate::recovery::packages::hash_file;
use iris_base::fs_util::{self, FileStamp, new_file::NewFile};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const LIMIT: usize = 65_536;

#[derive(PartialEq, Eq)]
enum Entry {
    Directory((u64, u64)),
    File(FileStamp),
}

#[derive(PartialEq, Eq)]
pub(super) struct Snapshot {
    entries: BTreeMap<PathBuf, Entry>,
    pub(super) bytes: u64,
    pub(super) files: usize,
}

impl Snapshot {
    pub(super) fn capture(root: &Path) -> Result<Self> {
        checked_root(root)?;
        let mut next = vec![PathBuf::new()];
        let mut entries = BTreeMap::new();
        let mut bytes = 0u64;
        let mut files = 0;
        while let Some(dir) = next.pop() {
            let path = root.join(&dir);
            checked_root(&path)?;
            let handle = fs_util::hold_directory(&path)?;
            let id = fs_util::file_object_id(&handle)?;
            entries.insert(dir.clone(), Entry::Directory(id));
            for child in fs::read_dir(&path)? {
                if next.len() + entries.len() >= LIMIT {
                    return Err(Failure::BadProfile);
                }
                let child = child?;
                let rel = dir.join(child.file_name());
                let meta = fs::symlink_metadata(child.path())?;
                if fs_util::is_symlink_or_reparse(&meta) {
                    return Err(Failure::BadProfile);
                }
                if meta.is_dir() {
                    next.push(rel);
                } else if meta.is_file() {
                    let (file, stamp) =
                        fs_util::open_stamped_file(&child.path())?.ok_or(Failure::BadProfile)?;
                    if !fs_util::has_single_link(&file)? {
                        return Err(Failure::BadProfile);
                    }
                    bytes = bytes.checked_add(stamp.len()).ok_or(Failure::BadProfile)?;
                    files += 1;
                    entries.insert(rel, Entry::File(stamp));
                } else {
                    return Err(Failure::BadProfile);
                }
            }
            if !fs_util::same_directory(&handle, &fs_util::open_directory(&path)?)? {
                return Err(Failure::BadProfile);
            }
        }
        Ok(Self {
            entries,
            bytes,
            files,
        })
    }

    pub(super) fn verify(&self, root: &Path) -> Result<()> {
        if *self != Self::capture(root)? {
            return Err(Failure::BadProfile);
        }
        Ok(())
    }

    pub(super) fn copy(&self, source: &Path, target: &Path) -> Result<()> {
        self.verify(source)?;
        let mut buf = vec![0; 256 * 1024];
        let mut space_checked = false;
        for (name, entry) in &self.entries {
            let dest = target.join(name);
            let Entry::File(expected) = entry else {
                private_directory(&dest)?;
                continue;
            };
            let path = source.join(name);
            checked_root(path.parent().ok_or(Failure::BadProfile)?)?;
            let (mut reader, stamp) =
                fs_util::open_stamped_file(&path)?.ok_or(Failure::BadProfile)?;
            if stamp != *expected || !fs_util::has_single_link(&reader)? {
                return Err(Failure::BadProfile);
            }
            let output = NewFile::selected(&dest)?;
            if !space_checked {
                output.check_space(self.bytes)?;
                space_checked = true;
            }
            let mut pending = output.stage(stamp.len(), None)?;
            let mut left = stamp.len();
            while left > 0 {
                let n = left.min(buf.len() as u64) as usize;
                reader.read_exact(&mut buf[..n])?;
                pending.append(&buf[..n])?;
                left -= n as u64;
            }
            // PendingFile independently re-reads the staged bytes before its
            // no-replace publication. Recheck the original on each gate.
            pending.publish(|| FileStamp::verify(&path, Some(&stamp)).is_ok())?;
        }
        for (name, entry) in self.entries.iter().rev() {
            if matches!(entry, Entry::Directory(_)) {
                sync_dir(&target.join(name))?;
            }
        }
        self.verify(source)
    }

    pub(super) fn verify_copy(&self, source: &Path, copy: &Path) -> Result<()> {
        let other = Self::capture(copy)?;
        if self.entries.len() != other.entries.len() || self.bytes != other.bytes {
            return Err(Failure::BadProfile);
        }
        for (name, original) in &self.entries {
            match (original, other.entries.get(name)) {
                (Entry::Directory(_), Some(Entry::Directory(_))) => {}
                (Entry::File(a), Some(Entry::File(b))) if a.len() == b.len() => {
                    let hash = |root: &Path, stamp: &FileStamp| {
                        let path = root.join(name);
                        checked_root(path.parent().ok_or(Failure::BadProfile)?)?;
                        let mut input =
                            fs_util::open_regular_file(&path)?.ok_or(Failure::BadProfile)?;
                        let (seen, digest) = hash_file(&mut input, stamp.len(), || Ok(()))?;
                        if seen != *stamp {
                            return Err(Failure::BadProfile);
                        }
                        Ok(digest)
                    };
                    if hash(source, a)? != hash(copy, b)? {
                        return Err(Failure::BadProfile);
                    }
                }
                _ => return Err(Failure::BadProfile),
            }
        }
        self.verify(source)?;
        other.verify(copy)
    }
}
