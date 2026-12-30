//! Profile-local denials only. This file can never approve a package, identify
//! a trusted key, extend an expiry, or replace a newer in-memory revocation.
use super::{LocalTrust, Revocations};
use crate::install::{InstallError, InstallStore};
use iris_api::v2::MESSAGE_LIMIT;
use iris_base::{
    bounded_json,
    fs_util::{self, FileStamp},
};
use std::{
    io,
    path::{Path, PathBuf},
};

fn read(
    store: &InstallStore,
    path: &Path,
) -> Result<(Revocations, Option<FileStamp>), InstallError> {
    let (revoked, stamp) = match fs_util::read_stamped_file_bounded(path, MESSAGE_LIMIT)? {
        None => (Revocations::default(), None),
        Some((bytes, stamp)) => {
            let records: Revocations = bounded_json::decode_exact(&bytes, MESSAGE_LIMIT)
                .map_err(|_| InstallError::CorruptRecord)?;
            if !records.valid() {
                return Err(InstallError::CorruptRecord);
            }
            (records, Some(stamp))
        }
    };
    FileStamp::verify(&store.revocations_path()?, stamp.as_ref())
        .map_err(|_| InstallError::Stale)?;
    Ok((revoked, stamp))
}

impl LocalTrust {
    /// Mark persisted revocations as unreadable so all clones fail closed and
    /// never revive revoked versions from cache or new approvals.
    pub fn mark_revocations_unavailable(&self) {
        if let Ok(mut state) = self.0.write() {
            state.revocations_unavailable = true;
        }
    }

    pub fn revocations_unavailable(&self) -> bool {
        self.0
            .read()
            .map_or(true, |state| state.revocations_unavailable)
    }

    /// Restore persisted revocations at profile startup before any scan or
    /// activation. A missing `plugins/` directory leaves a fresh profile empty
    /// without creating files; any corrupt store or revocation record seals
    /// this trust set fail-closed.
    pub fn restore_from_profile_dir(&self, plugins_dir: &Path) -> Result<(), InstallError> {
        match InstallStore::open(plugins_dir, crate::ProfileMode::Normal) {
            Ok(store) => self.restore_revocations(&store),
            Err(InstallError::Io(io::ErrorKind::NotFound)) => Ok(()),
            Err(error) => {
                self.mark_revocations_unavailable();
                Err(error)
            }
        }
    }

    /// Load denials before supplying any independently verified approvals.
    /// An empty profile remains empty. On read failure all clones fail closed.
    pub fn restore_revocations(&self, store: &InstallStore) -> Result<(), InstallError> {
        let path = self.bind_profile(store)?;
        self.merge_revocations(store, &path).map(drop)
    }

    fn bind_profile(&self, store: &InstallStore) -> Result<PathBuf, InstallError> {
        let path = store.revocations_path();
        let mut state = self.0.write().map_err(|_| InstallError::Untrusted)?;
        let path = path.inspect_err(|_| state.revocations_unavailable = true)?;
        match &state.revocations_path {
            None => state.revocations_path = Some(path.clone()),
            Some(bound) if bound.as_os_str() != path.as_os_str() => {
                return Err(InstallError::Stale);
            }
            Some(_) => {}
        }
        Ok(path)
    }

    fn merge_revocations(
        &self,
        store: &InstallStore,
        path: &Path,
    ) -> Result<Option<FileStamp>, InstallError> {
        let result = read(store, path);
        let mut state = self.0.write().map_err(|_| InstallError::Untrusted)?;
        if state.revocations_unavailable && matches!(result, Ok((_, None))) {
            return Err(InstallError::CorruptRecord);
        }
        state.revocations_unavailable = result.is_err();
        let (revoked, stamp) = result?;
        state.revoked.merge(revoked);
        Ok(stamp)
    }

    /// Call from the profile writer after applying a revocation immediately.
    /// Merge the current disk state under the writer lock, including changes
    /// made since the last scan. A failed write never undoes a live denial.
    pub fn persist_revocations(&self, store: &InstallStore) -> Result<(), InstallError> {
        let path = self.bind_profile(store)?;
        let _writer = fs_util::lock_file(&path.with_extension("lock"))?;
        let original = self.merge_revocations(store, &path)?;
        let bytes = {
            let state = self.0.read().map_err(|_| InstallError::Untrusted)?;
            if state.revocations_unavailable || !state.revoked.valid() {
                return Err(InstallError::CorruptRecord);
            }
            bounded_json::encode(&state.revoked, MESSAGE_LIMIT).map_err(|_| InstallError::Limit)?
        };
        fs_util::atomic_write_private_checked(&path, bytes, || {
            let checked = store.revocations_path().map_err(io::Error::other)?;
            FileStamp::verify(&checked, original.as_ref())
        })?;
        Ok(())
    }
}
