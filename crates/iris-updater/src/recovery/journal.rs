//! One durable selector. Never write into, copy, or remove either generation.
use super::engine::*;
use super::packages::{Target, sha256};
use iris_base::{
    bounded_json,
    fs_util::{self, FileStamp},
};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::path::{Component, Path, PathBuf};

const LIMIT: usize = 8 * 1024;
const SELECTOR: &str = "update-pair.json";
const LOCK: &str = "update-pair.lock";

// Only opaque generation IDs survive. In particular there are no account
// tokens, authorization snapshots or file paths to follow during recovery.
#[derive(Serialize, Deserialize)]
struct StoredPair(u64, Digest, u64, u64, u32);

impl From<Pair> for StoredPair {
    fn from(p: Pair) -> Self {
        Self(
            p.program.sequence,
            p.program.tree,
            p.data.profile,
            p.data.generation,
            p.data.format,
        )
    }
}

impl From<StoredPair> for Pair {
    fn from(p: StoredPair) -> Self {
        Self {
            program: Program {
                sequence: p.0,
                tree: p.1,
            },
            data: Data {
                profile: p.2,
                generation: p.3,
                format: p.4,
            },
        }
    }
}

#[derive(Serialize, Deserialize)]
enum Step {
    Prepared(StoredPair),
    Trial(StoredPair),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    target: Target,
    active: StoredPair,
    retained: Option<StoredPair>,
    pending: Option<Step>,
    highest: (u64, Digest),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Frame {
    record: Record,
    // Corruption detection only. The live launcher independently validates
    // program identity, profile generation and non-rollbackable revocations.
    checksum: Digest,
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    bounded_json::encode(value, LIMIT).map_err(|_| Failure::InvalidRecord)
}

pub(super) fn checked_root(root: &Path) -> Result<()> {
    #[cfg(windows)]
    if !matches!(
        root.components().next(),
        Some(Component::Prefix(p)) if matches!(
            p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)
        )
    ) || root.components().any(|c| {
        matches!(c, Component::Normal(s)
        if s.as_encoded_bytes().contains(&b':') || s.as_encoded_bytes().ends_with(b".")
            || s.as_encoded_bytes().ends_with(b" "))
    }) {
        return Err(Failure::InvalidRecord);
    }
    if !root.is_absolute()
        || root.parent().is_none()
        || root.as_os_str().as_encoded_bytes().starts_with(b"//")
        || root
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(Failure::InvalidRecord);
    }
    // Check from the filesystem root down, before following any child path.
    for dir in root
        .ancestors()
        .filter(|p| p.is_absolute())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        let m = fs::symlink_metadata(dir)?;
        if !m.is_dir() || fs_util::is_symlink_or_reparse(&m) {
            return Err(Failure::InvalidRecord);
        }
    }
    Ok(())
}

pub(super) struct Journal {
    pub target: Target,
    root: PathBuf,
    lock: File,
    stamp: Option<FileStamp>,
    // Cleared before any publication. Failed durability must force a reopen.
    state: Option<State>,
    highest: (u64, Digest),
}

/// Hold the selector stable throughout a reviewed read-only operation. A
/// shared reader cannot retire a pending trial or change the selected pair.
pub(super) struct ReadLease(Journal);

impl ReadLease {
    pub(super) fn state(&self) -> Result<State> {
        self.0.state()
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        // Explicitly release the OS lock before closing the handle so a
        // concurrent child spawn (Unix fork before O_CLOEXEC exec) cannot keep
        // the duplicated open file description locked past drop.
        let _ = self.lock.unlock();
    }
}

impl Journal {
    fn new(root: &Path, target: Target, lock: File) -> Self {
        Self {
            target,
            root: root.to_path_buf(),
            lock,
            stamp: None,
            state: None,
            highest: (0, [0; 32]),
        }
    }

    pub fn create(root: &Path, target: Target, active: Pair) -> Result<Self> {
        checked_root(root)?;
        FileStamp::verify(&root.join(SELECTOR), None)?;
        let mut journal = Self::new(root, target, fs_util::lock_file(&root.join(LOCK))?);
        journal.highest.0 = active.program.sequence;
        journal.publish(State::initial(active))?;
        Ok(journal)
    }

    pub fn open(root: &Path, target: Target) -> Result<Self> {
        Self::existing(root, target, false)
    }

    /// Never create a control directory, lock or selector on a diagnostic read.
    /// Do not return the journal itself: only the writer can publish changes.
    pub(super) fn inspect(root: &Path, target: Target) -> Result<ReadLease> {
        Self::existing(root, target, true).map(ReadLease)
    }

    // A previous owner may still hold the original lock. Creating another
    // lock after a partial restore would give two owners different leases.
    fn existing(root: &Path, target: Target, shared: bool) -> Result<Self> {
        checked_root(root)?;
        let lock = fs_util::open_regular_file(&root.join(LOCK))?.ok_or(Failure::InvalidRecord)?;
        let acquired = if shared {
            lock.try_lock_shared()
        } else {
            lock.try_lock()
        };
        acquired.map_err(|e| match e {
            fs::TryLockError::WouldBlock => Failure::NotReady,
            fs::TryLockError::Error(error) => Failure::from(error),
        })?;
        Self::new(root, target, lock).load()
    }

    fn load(mut self) -> Result<Self> {
        let (bytes, stamp) = fs_util::read_stamped_file_bounded(&self.root.join(SELECTOR), LIMIT)?
            .ok_or(Failure::InvalidRecord)?;
        let frame: Frame =
            bounded_json::decode(&bytes, LIMIT).map_err(|_| Failure::InvalidRecord)?;
        if frame.record.target != self.target
            || sha256(&encode(&frame.record)?) != frame.checksum
            || encode(&frame)? != bytes
        {
            return Err(Failure::InvalidRecord);
        }
        let r = frame.record;
        let state = State {
            active: r.active.into(),
            retained: r.retained.map(Into::into),
            pending: r.pending.map(|step| match step {
                Step::Prepared(p) => Pending::Prepared(p.into()),
                Step::Trial(p) => Pending::Trial(p.into()),
            }),
        };
        self.highest = r.highest;
        self.stamp = Some(stamp);
        self.validate(state)?;
        self.state = Some(state);
        Ok(self)
    }

    fn validate(&self, state: State) -> Result<()> {
        if !state.valid()
            || state.active.program.sequence > self.highest.0
            || state.pending.is_some_and(|step| {
                let (Pending::Prepared(p) | Pending::Trial(p)) = step;
                p.program.sequence != self.highest.0
            })
        {
            return Err(Failure::InvalidRecord);
        }
        self.check_files()
    }

    fn check_files(&self) -> Result<()> {
        checked_root(&self.root)?;
        let identity = FileStamp::from_file(&self.lock, &self.lock.metadata()?)?;
        FileStamp::verify(&self.root.join(LOCK), Some(&identity))?;
        FileStamp::verify(&self.root.join(SELECTOR), self.stamp.as_ref())?;
        Ok(())
    }

    pub fn state(&self) -> Result<State> {
        self.check_files()?;
        self.state.ok_or(Failure::InvalidRecord)
    }

    #[cfg(test)]
    pub(super) fn clone_lock(&self) -> File {
        self.lock.try_clone().unwrap()
    }

    pub fn baseline(&self) -> Result<Pair> {
        let s = self.state()?;
        if s.pending.is_some() {
            return Err(Failure::NotReady);
        }
        Ok(s.active)
    }

    pub fn current(&self, sequence: u64, manifest: Digest) -> bool {
        self.highest == (sequence, manifest)
    }

    /// Retries may reuse the exact same signed manifest. Never accept an
    /// older or equivocated offer, even following a failed trial.
    pub fn observe(&mut self, sequence: u64, manifest: Digest) -> Result<()> {
        let state = self.state()?;
        if self.current(sequence, manifest) {
            return Ok(());
        }
        if sequence <= self.highest.0 {
            return Err(Failure::Replay);
        }
        self.highest = (sequence, manifest);
        self.publish(state)
    }

    pub fn publish(&mut self, state: State) -> Result<()> {
        self.state = None;
        self.validate(state)?;
        let record = Record {
            target: self.target.clone(),
            active: state.active.into(),
            retained: state.retained.map(Into::into),
            pending: state.pending.map(|step| match step {
                Pending::Prepared(p) => Step::Prepared(p.into()),
                Pending::Trial(p) => Step::Trial(p.into()),
            }),
            highest: self.highest,
        };
        let checksum = sha256(&encode(&record)?);
        let bytes = encode(&Frame { record, checksum })?;
        let path = self.root.join(SELECTOR);
        let file = fs_util::atomic_write_private_checked(&path, bytes, || {
            self.check_files()
                .map_err(|_| std::io::ErrorKind::AlreadyExists.into())
        })?;
        #[cfg(unix)]
        File::open(&self.root)?.sync_all()?;
        self.stamp = Some(FileStamp::published(&path, file)?);
        self.check_files()?;
        self.state = Some(state);
        Ok(())
    }
}
