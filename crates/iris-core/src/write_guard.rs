//! Unified atomic Fail-Closed write guard shared by `iris-core` persistence stores.
//!
//! Tracks whether disk writes are permitted (`None`), blocked due to a load/parse/validation
//! error (`LoadError`), or blocked due to a pending or incomplete profile restore conflict
//! (`RestoreConflict`). Storing the state in an `AtomicU8` preserves interior mutability for
//! `&self` save paths while keeping a single source of truth across all stores.

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};

/// Fail-Closed write-block state for a persistent store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum WriteBlock {
    #[default]
    None = 0,
    LoadError = 1,
    RestoreConflict = 2,
}

/// Thread-safe, cloneable Fail-Closed write guard.
#[derive(Debug, Default)]
pub struct WriteGuard(AtomicU8);

impl WriteGuard {
    pub const fn new(state: WriteBlock) -> Self {
        Self(AtomicU8::new(state as u8))
    }

    pub const fn load_error() -> Self {
        Self::new(WriteBlock::LoadError)
    }

    pub const fn restore_conflict() -> Self {
        Self::new(WriteBlock::RestoreConflict)
    }

    pub fn state(&self) -> WriteBlock {
        match self.0.load(Ordering::Acquire) {
            1 => WriteBlock::LoadError,
            2 => WriteBlock::RestoreConflict,
            _ => WriteBlock::None,
        }
    }

    pub fn is_blocked(&self) -> bool {
        self.state() != WriteBlock::None
    }

    pub fn has_restore_conflict(&self) -> bool {
        self.state() == WriteBlock::RestoreConflict
    }

    pub fn set(&self, state: WriteBlock) {
        self.0.store(state as u8, Ordering::Release);
    }

    pub fn clear(&self) {
        self.set(WriteBlock::None);
    }

    /// Transitions `None -> LoadError` without downgrading an active `RestoreConflict`.
    pub fn mark_load_error(&self) {
        let _ = self.0.compare_exchange(
            WriteBlock::None as u8,
            WriteBlock::LoadError as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    /// Marks the guard blocked due to a restore conflict or incomplete rollback.
    pub fn mark_restore_conflict(&self) {
        self.set(WriteBlock::RestoreConflict);
    }

    /// Propagates a `LoadError` or `RestoreConflict` from a candidate guard onto
    /// `self` without downgrading an existing `RestoreConflict`.
    pub fn merge_from(&self, other: &Self) {
        match other.state() {
            WriteBlock::None => {}
            WriteBlock::LoadError => self.mark_load_error(),
            WriteBlock::RestoreConflict => self.mark_restore_conflict(),
        }
    }
}

/// Shared Fail-Closed JSON persistence state machine for profile stores
/// (`locations.json`, `keymap.json`, `presets.json`).
///
/// Enforces: write-block check -> restore save guard -> bounded read of existing
/// file -> caller-provided render/validation -> atomic write, latching
/// `WriteBlock::LoadError` on `InvalidData` to protect corrupt or future-schema files.
pub(crate) fn save_fail_closed_json(
    path: &Path,
    write_guard: &WriteGuard,
    file_label: &str,
    max_bytes: usize,
    render: impl FnOnce(Option<&str>) -> io::Result<String>,
) -> io::Result<()> {
    if write_guard.is_blocked() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{file_label} is write-blocked"),
        ));
    }
    let _guard = crate::profile_restore::guard_save(path)?;
    let existing = match crate::fs_util::read_regular_utf8_bounded(path, max_bytes) {
        Ok(existing) => existing,
        Err(err) => {
            if err.kind() == io::ErrorKind::InvalidData {
                write_guard.mark_load_error();
            }
            return Err(err);
        }
    };
    let json = match render(existing.as_deref()) {
        Ok(json) => json,
        Err(err) => {
            if err.kind() == io::ErrorKind::InvalidData {
                write_guard.mark_load_error();
            }
            return Err(err);
        }
    };
    crate::fs_util::atomic_write(path, json)
}

/// Runs a shadow-candidate persistence closure against a fresh `WriteGuard` and
/// propagates any latched write block back onto `target_guard` when persistence fails.
pub(crate) fn commit_shadow_write<T, E>(
    target_guard: &WriteGuard,
    persist: impl FnOnce(&WriteGuard) -> Result<T, E>,
) -> Result<T, E> {
    let candidate_guard = WriteGuard::default();
    let result = persist(&candidate_guard);
    if result.is_err() {
        target_guard.merge_from(&candidate_guard);
    }
    result
}

impl Clone for WriteGuard {
    fn clone(&self) -> Self {
        Self::new(self.state())
    }
}

impl PartialEq for WriteGuard {
    fn eq(&self, other: &Self) -> bool {
        self.state() == other.state()
    }
}

impl Eq for WriteGuard {}

#[cfg(test)]
mod tests {
    use super::{WriteBlock, WriteGuard};

    #[test]
    fn write_guard_transitions_and_preserves_restore_conflict() {
        let guard = WriteGuard::default();
        assert_eq!(guard.state(), WriteBlock::None);
        assert!(!guard.is_blocked());
        assert!(!guard.has_restore_conflict());

        guard.mark_load_error();
        assert_eq!(guard.state(), WriteBlock::LoadError);
        assert!(guard.is_blocked());
        assert!(!guard.has_restore_conflict());

        guard.mark_restore_conflict();
        assert_eq!(guard.state(), WriteBlock::RestoreConflict);
        assert!(guard.is_blocked());
        assert!(guard.has_restore_conflict());

        // A subsequent load/parse error must not downgrade RestoreConflict.
        guard.mark_load_error();
        assert_eq!(guard.state(), WriteBlock::RestoreConflict);

        let cloned = guard.clone();
        assert_eq!(cloned, guard);
        assert!(cloned.has_restore_conflict());

        guard.clear();
        assert_eq!(guard.state(), WriteBlock::None);
        assert!(!guard.is_blocked());
        assert_ne!(cloned, guard);
    }
}
