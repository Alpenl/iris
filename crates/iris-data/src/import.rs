//! Explicit, read-only import of selected preferences, media data and notes.
//!
//! No discovery, automatic migration, permission transfer or fallback.
//! The caller must already own a normal Next profile. Existing preferences
//! that differ require a separate target and are never merged or overwritten.
pub mod media;
pub mod notes;
mod parse;
mod source;

use crate::{
    Profile,
    config::{Change, Config, Preferences},
    profile::next_session,
};
use iris_base::fs_util::FileStamp;
use parse::Mapping;
use ring::digest::{self, Digest};
use source::{Snapshot, Version};
use std::{fmt, io, path::Path};

/// Deliberately contains no user paths, key names or raw input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportError {
    Unavailable,
    Busy,
    Unfinished,
    InvalidSource,
    NoPreferences,
    SourceChanged,
    TargetChanged,
    Conflict,
    Expired,
    Target(io::ErrorKind),
    Database(crate::db::DbError),
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "legacy import {self:?}")
    }
}

impl std::error::Error for ImportError {}

impl From<crate::db::DbError> for ImportError {
    fn from(error: crate::db::DbError) -> Self {
        match error {
            crate::db::DbError::Conflict => Self::Conflict,
            crate::db::DbError::Stale => Self::TargetChanged,
            other => Self::Database(other),
        }
    }
}

impl From<io::Error> for ImportError {
    fn from(err: io::Error) -> Self {
        // Config's final preflight transports the source rejection unchanged.
        if let Some(reason) = err.get_ref().and_then(|e| e.downcast_ref::<Self>()) {
            return *reason;
        }
        match err.kind() {
            io::ErrorKind::AlreadyExists => Self::TargetChanged,
            kind => Self::Target(kind),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ready,
    AlreadyMatches,
    Conflict,
    Expired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Imported,
    AlreadyMatches,
}

/// The source bytes and shared locks are dropped before returning to the
/// caller. Only supported preferences and private revision evidence survive.
pub struct Preview {
    transaction: u64,
    source: Version,
    fingerprint: Digest,
    session: u64,
    target: Option<FileStamp>,
    current: Preferences,
    mapping: Mapping,
    status: Status,
    write_bytes: usize,
}

/// Inspect only the explicitly selected legacy directory, on a worker thread.
pub fn preview(source: &Path, target: &Profile) -> Result<Preview, ImportError> {
    let snapshot = Snapshot::read(source, target.root()?)?;
    let mapping = Mapping::parse(&snapshot.bytes)?;
    let config = Config::open(target)?;
    let (status, write_bytes) = if config.stamp().is_none() {
        (Status::Ready, config.preview_bytes(&mapping.changes)?)
    } else if mapping.differences(config.preferences()) == 0 {
        (Status::AlreadyMatches, 0)
    } else {
        (Status::Conflict, 0)
    };
    snapshot.verify()?;
    Ok(Preview {
        transaction: next_session()?,
        source: snapshot.version,
        fingerprint: digest::digest(&digest::SHA256, &snapshot.bytes),
        session: target.session_id(),
        target: config.stamp(),
        current: config.preferences().clone(),
        mapping,
        status,
        write_bytes,
    })
}

impl Preview {
    /// Process-local correlation for this preview and its retries.
    pub fn transaction_id(&self) -> u64 {
        self.transaction
    }
    pub fn source(&self) -> &Path {
        &self.source.identity.root
    }
    pub fn source_bytes(&self) -> u64 {
        self.source.file.len()
    }
    /// Encoded settings bytes to be written, excluding filesystem overhead.
    pub fn write_bytes(&self) -> usize {
        self.write_bytes
    }
    pub fn current(&self) -> &Preferences {
        &self.current
    }
    /// All supported source values, including those matching defaults.
    pub fn changes(&self) -> &[Change] {
        &self.mapping.changes
    }
    /// Omitted entries are counted without retaining their keys or values.
    pub fn omitted(&self) -> usize {
        self.mapping.omitted
    }
    pub fn difference_count(&self) -> usize {
        self.mapping.differences(&self.current)
    }
    pub fn status(&self) -> Status {
        self.status
    }

    /// No user decision is retained on disk. Dropping a preview is equivalent.
    pub fn cancel(self) {}

    /// Confirm exactly this snapshot in the original profile session. Both
    /// legacy writer locks stay held through the complete Next publication.
    pub fn confirm(&mut self, target: &Profile) -> Result<Outcome, ImportError> {
        self.apply(target, None)
    }

    /// A running profile must publish through its existing writer so edits
    /// still in flight see the correct per-field revisions after import.
    pub fn confirm_active(&mut self, config: &mut Config<'_>) -> Result<Outcome, ImportError> {
        self.apply(config.profile(), Some(config))
    }

    fn apply<'p>(
        &mut self,
        target: &'p Profile,
        active: Option<&mut Config<'p>>,
    ) -> Result<Outcome, ImportError> {
        if self.status == Status::Expired {
            return Err(ImportError::Expired);
        }
        let result = self.checked_confirm(target, active);
        match result {
            Ok(_) => self.status = Status::AlreadyMatches,
            Err(ImportError::Target(_) | ImportError::Conflict) => return result,
            Err(_) => self.status = Status::Expired,
        }
        self.write_bytes = 0;
        result
    }

    fn checked_confirm<'p>(
        &mut self,
        target: &'p Profile,
        active: Option<&mut Config<'p>>,
    ) -> Result<Outcome, ImportError> {
        if self.session != target.session_id() {
            return Err(ImportError::TargetChanged);
        }
        let snapshot = Snapshot::read(self.source(), target.root()?)?;
        if snapshot.version != self.source
            || digest::digest(&digest::SHA256, &snapshot.bytes).as_ref()
                != self.fingerprint.as_ref()
        {
            return Err(ImportError::SourceChanged);
        }
        let mut disk = Config::open(target).map_err(|err| match err.kind() {
            io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput => ImportError::TargetChanged,
            _ => ImportError::from(err),
        })?;
        if disk.stamp() != self.target || disk.preferences() != &self.current {
            return Err(ImportError::TargetChanged);
        }
        let config = active.unwrap_or(&mut disk);
        if config.stamp() != self.target || config.preferences() != &self.current {
            return Err(ImportError::TargetChanged);
        }
        snapshot.verify()?;
        match self.status() {
            Status::AlreadyMatches => return Ok(Outcome::AlreadyMatches),
            Status::Conflict => return Err(ImportError::Conflict),
            Status::Expired => return Err(ImportError::Expired),
            Status::Ready => {}
        }
        config.apply(config.revision(), self.changes(), || {
            snapshot.verify().map_err(io::Error::other)
        })?;
        self.target = config.stamp();
        self.current = config.preferences().clone();
        Ok(Outcome::Imported)
    }
}
