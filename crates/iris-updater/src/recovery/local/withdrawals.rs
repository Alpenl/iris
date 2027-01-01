//! The local deny-list is independent of the selector and all work snapshots.
//! Only a fresh installation may create it. A digest is never removed here.
use super::{Digest, Failure, Result, checked_root, sync_dir};
use crate::recovery::packages::sha256;
use iris_base::{
    bounded_json,
    fs_util::{self, FileStamp},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

const LIMIT: usize = 1024 * 1024;
const RECORD: &str = "programs.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    programs: BTreeSet<Digest>,
    checksum: Digest,
}

fn encode(programs: BTreeSet<Digest>) -> Result<Vec<u8>> {
    let raw = bounded_json::encode(&programs, LIMIT).map_err(|_| Failure::InvalidRecord)?;
    bounded_json::encode(
        &Record {
            programs,
            checksum: sha256(&raw),
        },
        LIMIT,
    )
    .map_err(|_| Failure::InvalidRecord)
}

pub(super) struct Withdrawals {
    directory: PathBuf,
    stamp: FileStamp,
    programs: BTreeSet<Digest>,
}

impl Withdrawals {
    pub(super) fn create(directory: &Path) -> Result<()> {
        checked_root(directory)?;
        fs_util::atomic_write_private_at(&directory.join(RECORD), encode(BTreeSet::new())?, None)?;
        sync_dir(directory)
    }

    pub(super) fn open(directory: &Path) -> Result<Self> {
        checked_root(directory)?;
        let path = directory.join(RECORD);
        let (bytes, stamp) =
            fs_util::read_stamped_file_bounded(&path, LIMIT)?.ok_or(Failure::InvalidRecord)?;
        let record: Record =
            bounded_json::decode(&bytes, LIMIT).map_err(|_| Failure::InvalidRecord)?;
        if encode(record.programs.clone())? != bytes {
            return Err(Failure::InvalidRecord);
        }
        FileStamp::verify(&path, Some(&stamp))?;
        Ok(Self {
            directory: directory.into(),
            stamp,
            programs: record.programs,
        })
    }

    // Authorization also runs between transfer chunks. Reuse the decoded
    // record only while the exact revision is still present on disk.
    fn refresh(&mut self) -> Result<()> {
        checked_root(&self.directory)?;
        let current =
            FileStamp::read(&self.directory.join(RECORD))?.ok_or(Failure::InvalidRecord)?;
        if self.stamp != current {
            let next = Self::open(&self.directory)?;
            if !self.programs.is_subset(&next.programs) {
                return Err(Failure::InvalidRecord);
            }
            *self = next;
        }
        Ok(())
    }

    pub(super) fn contains(&mut self, tree: Digest) -> Result<bool> {
        self.refresh()?;
        Ok(self.programs.contains(&tree))
    }

    pub(super) fn check(&mut self, tree: Digest) -> Result<()> {
        if self.contains(tree)? {
            return Err(Failure::ProgramRevoked);
        }
        Ok(())
    }

    pub(super) fn revoke(&mut self, tree: Digest) -> Result<()> {
        checked_root(&self.directory)?;
        let lock = self.directory.join("programs.lock");
        let writer = fs_util::lock_file(&lock)?;
        let lease = FileStamp::from_file(&writer, &writer.metadata()?)?;
        self.refresh()?;
        let mut next = self.programs.clone();
        if !next.insert(tree) {
            return sync_dir(&self.directory);
        }
        let path = self.directory.join(RECORD);
        fs_util::atomic_write_private_checked(&path, encode(next)?, || {
            FileStamp::verify(&lock, Some(&lease))?;
            FileStamp::verify(&path, Some(&self.stamp))
        })?;
        sync_dir(&self.directory)?;
        self.refresh()?;
        if !self.programs.contains(&tree) {
            return Err(Failure::InvalidRecord);
        }
        Ok(())
    }
}
