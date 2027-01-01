//! Deny-list and its independently stored revision. Never restore a revision
//! from a selector, program, profile or copy of the revocations directory.
//! Only the live host can authorize a launch, even with a matching local
//! revision. This is not protection against rolling back the entire device.
use super::{Digest, Failure, Result, checked_root, sync_dir};
use crate::recovery::packages::sha256;
use iris_base::{
    bounded_json,
    fs_util::{self, FileStamp},
};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

const LIMIT: usize = 1024 * 1024;
const RECORD: &str = "revocations/programs.json";
const HEAD: &str = "withdrawal-head";

fn encode(programs: &BTreeSet<Digest>) -> Result<Vec<u8>> {
    bounded_json::encode(programs, LIMIT).map_err(|_| Failure::InvalidRecord)
}

pub(super) struct Withdrawals {
    security: PathBuf,
    ledger: FileStamp,
    head: FileStamp,
    programs: BTreeSet<Digest>,
}

impl Withdrawals {
    pub(super) fn create(security: &Path) -> Result<()> {
        let directory = security.join("revocations");
        checked_root(&directory)?;
        let bytes = encode(&BTreeSet::new())?;
        fs_util::atomic_write_private_at(&security.join(RECORD), &bytes, None)?;
        sync_dir(&directory)?;
        fs_util::atomic_write_private_at(&security.join(HEAD), sha256(&bytes), None)?;
        sync_dir(security)
    }

    pub(super) fn open(security: &Path) -> Result<Self> {
        checked_root(&security.join("revocations"))?;
        let path = security.join(RECORD);
        let revision = security.join(HEAD);
        let (bytes, ledger) =
            fs_util::read_stamped_file_bounded(&path, LIMIT)?.ok_or(Failure::InvalidRecord)?;
        let (checksum, head) =
            fs_util::read_stamped_file_bounded(&revision, 32)?.ok_or(Failure::InvalidRecord)?;
        if sha256(&bytes) != checksum.as_slice() {
            return Err(Failure::InvalidRecord);
        }
        let programs = bounded_json::decode(&bytes, LIMIT).map_err(|_| Failure::InvalidRecord)?;
        if encode(&programs)? != bytes {
            return Err(Failure::InvalidRecord);
        }
        FileStamp::verify(&path, Some(&ledger))?;
        FileStamp::verify(&revision, Some(&head))?;
        Ok(Self {
            security: security.into(),
            ledger,
            head,
            programs,
        })
    }

    // Authorization also runs between transfer chunks. Reuse the decoded
    // record only while both revisions are unchanged.
    fn refresh(&mut self) -> Result<()> {
        checked_root(&self.security.join("revocations"))?;
        if FileStamp::read(&self.security.join(RECORD))?.as_ref() != Some(&self.ledger)
            || FileStamp::read(&self.security.join(HEAD))?.as_ref() != Some(&self.head)
        {
            let next = Self::open(&self.security)?;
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
        let directory = self.security.join("revocations");
        checked_root(&directory)?;
        let lock = self.security.join("programs.lock");
        let writer = fs_util::lock_file(&lock)?;
        let lease = FileStamp::from_file(&writer, &writer.metadata()?)?;
        self.refresh()?;
        let mut next = self.programs.clone();
        if !next.insert(tree) {
            return sync_dir(&self.security);
        }
        let path = self.security.join(RECORD);
        let revision = self.security.join(HEAD);
        let bytes = encode(&next)?;
        let guard = |ledger| {
            FileStamp::verify(&lock, Some(&lease))?;
            FileStamp::verify(&revision, Some(&self.head))?;
            FileStamp::verify(&path, Some(ledger))
        };
        let written = fs_util::atomic_write_private_checked(&path, &bytes, || guard(&self.ledger))?;
        let ledger = FileStamp::published(&path, written)?;
        sync_dir(&directory)?;
        // The separate head is the commit point. If interrupted here the
        // mismatch blocks launch and export. Never roll the table back, or
        // blindly bless bytes from a partial restore by rebuilding its head.
        fs_util::atomic_write_private_checked(&revision, sha256(&bytes), || guard(&ledger))?;
        sync_dir(&self.security)?;
        self.refresh()?;
        if !self.programs.contains(&tree) {
            return Err(Failure::InvalidRecord);
        }
        Ok(())
    }
}
