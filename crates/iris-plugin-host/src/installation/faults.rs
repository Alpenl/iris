//! Persistent version-scoped Wasm initialization fault attribution and
//! suspension records (`<plugins_root>/faults/<installation_id>.json`).
use super::valid_identity;
use crate::json_error;
use iris_api::v2::{ErrorCode, MESSAGE_LIMIT};
use iris_core::{bounded_json, fs_util};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, VecDeque},
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

const FAULT_SCHEMA_VERSION: u32 = 1;
const MAX_FAULT_VERSIONS: usize = 16;
const MAX_REMOVED_INSTALLATIONS: usize = 1024;
pub(crate) const NORMAL_INIT_FAILURE_THRESHOLD: u32 = 2;
pub(crate) const UPDATE_CANDIDATE_FAILURE_THRESHOLD: u32 = 1;

/// Classifies the cause of an initialization failure so non-attributable host,
/// network, cancellation, revocation, or quota failures never suspend a plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InitFailureCause {
    /// Attributable plugin Wasm compile/instantiate/init fault (trap, timeout,
    /// invalid ABI/command, guest init error reply).
    WasmFault(ErrorCode),
    /// Non-attributable external or host-side interruption (network, cancel,
    /// revocation, host quota, I/O error).
    ExternalOrHost(ErrorCode),
}

impl InitFailureCause {
    pub(crate) fn code(self) -> ErrorCode {
        match self {
            Self::WasmFault(code) | Self::ExternalOrHost(code) => code,
        }
    }

    pub(crate) fn is_attributable(self) -> bool {
        match self {
            Self::ExternalOrHost(_) => false,
            Self::WasmFault(code) => is_attributable_init_error_code(code),
        }
    }
}

pub(crate) fn is_attributable_init_error_code(code: ErrorCode) -> bool {
    !matches!(
        code,
        ErrorCode::Cancelled
            | ErrorCode::IoError
            | ErrorCode::Backpressure
            | ErrorCode::QuotaExceeded
            | ErrorCode::AuthFailed
            | ErrorCode::StaleHandle
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultVersionRecord {
    pub version: String,
    pub content_digest: [u8; 32],
    pub consecutive_init_failures: u32,
    pub suspended: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<i32>,
    #[serde(default)]
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultIsolationRecord {
    pub schema: u32,
    pub installation_id: String,
    pub entries: Vec<FaultVersionRecord>,
}

impl FaultIsolationRecord {
    fn empty(installation_id: &str) -> Self {
        Self {
            schema: FAULT_SCHEMA_VERSION,
            installation_id: installation_id.to_owned(),
            entries: Vec::new(),
        }
    }

    pub fn entry(&self, version: &str, content_digest: [u8; 32]) -> Option<&FaultVersionRecord> {
        self.entries
            .iter()
            .find(|e| e.version == version && e.content_digest == content_digest)
    }

    pub fn entry_by_digest(&self, content_digest: [u8; 32]) -> Option<&FaultVersionRecord> {
        self.entries
            .iter()
            .find(|e| e.content_digest == content_digest)
    }
}

#[derive(Default)]
struct FaultStoreSync {
    removed: BTreeSet<String>,
    removed_order: VecDeque<String>,
}

impl FaultStoreSync {
    fn mark_removed(&mut self, installation_id: &str) {
        if self.removed.contains(installation_id) {
            self.removed_order.retain(|id| id != installation_id);
        } else {
            while self.removed.len() >= MAX_REMOVED_INSTALLATIONS {
                let Some(oldest) = self.removed_order.pop_front() else {
                    break;
                };
                self.removed.remove(&oldest);
            }
            self.removed.insert(installation_id.to_owned());
        }
        self.removed_order.push_back(installation_id.to_owned());
    }

    fn allow(&mut self, installation_id: &str) {
        if self.removed.remove(installation_id) {
            self.removed_order.retain(|id| id != installation_id);
        }
    }
}

#[derive(Clone)]
pub(crate) struct FaultStore {
    dir: PathBuf,
    sync: Arc<Mutex<FaultStoreSync>>,
}

impl FaultStore {
    pub(crate) fn new(plugins_root: &Path) -> Self {
        Self {
            dir: plugins_root.join("faults"),
            sync: Arc::new(Mutex::new(FaultStoreSync::default())),
        }
    }

    pub(crate) fn allow_installation(&self, installation_id: &str) {
        if valid_identity(installation_id) {
            self.sync
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .allow(installation_id);
        }
    }

    fn path_for(&self, installation_id: &str) -> Result<PathBuf, ErrorCode> {
        if !valid_identity(installation_id) {
            return Err(ErrorCode::InvalidArgument);
        }
        Ok(self.dir.join(format!("{installation_id}.json")))
    }

    pub(crate) fn read(&self, installation_id: &str) -> Result<FaultIsolationRecord, ErrorCode> {
        let guard = self.sync.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.removed.contains(installation_id) {
            let _ = self.path_for(installation_id)?;
            return Ok(FaultIsolationRecord::empty(installation_id));
        }
        self.read_unlocked(installation_id)
    }

    fn read_unlocked(&self, installation_id: &str) -> Result<FaultIsolationRecord, ErrorCode> {
        let path = self.path_for(installation_id)?;
        let Some(bytes) =
            fs_util::read_regular_file_bounded(&path, MESSAGE_LIMIT).map_err(|err| {
                if err.kind() == ErrorKind::InvalidData {
                    ErrorCode::QuotaExceeded
                } else {
                    ErrorCode::IoError
                }
            })?
        else {
            return Ok(FaultIsolationRecord::empty(installation_id));
        };
        let record: FaultIsolationRecord =
            bounded_json::decode(&bytes, MESSAGE_LIMIT).map_err(json_error)?;
        if record.schema != FAULT_SCHEMA_VERSION
            || record.installation_id != installation_id
            || record.entries.len() > MAX_FAULT_VERSIONS
        {
            return Err(ErrorCode::InvalidArgument);
        }
        Ok(record)
    }

    fn write_unlocked(&self, record: &FaultIsolationRecord) -> Result<(), ErrorCode> {
        let path = self.path_for(&record.installation_id)?;
        let bytes = bounded_json::encode(record, MESSAGE_LIMIT).map_err(json_error)?;
        fs_util::atomic_write_private(&path, bytes).map_err(|_| ErrorCode::IoError)
    }

    pub(crate) fn version_state(
        &self,
        installation_id: &str,
        version: Option<&str>,
        content_digest: [u8; 32],
    ) -> Result<Option<FaultVersionRecord>, ErrorCode> {
        let record = self.read(installation_id)?;
        Ok(record
            .entries
            .iter()
            .find(|e| matches_entry(e, version, content_digest))
            .cloned())
    }

    /// Records a single initialization attempt failure for `(installation_id, version, content_digest)`.
    /// When `version` is `None` (e.g. corrupt archive with unreadable manifest), keys strictly by
    /// `content_digest`. Non-attributable causes never increment counters or suspend the plugin.
    pub(crate) fn record_init_failure(
        &self,
        installation_id: &str,
        version: Option<&str>,
        content_digest: [u8; 32],
        cause: InitFailureCause,
        pending_first_use: bool,
    ) -> Result<FaultVersionRecord, ErrorCode> {
        let guard = self.sync.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self.path_for(installation_id)?;
        if guard.removed.contains(installation_id) {
            return Ok(FaultVersionRecord {
                version: version.unwrap_or_default().to_owned(),
                content_digest,
                consecutive_init_failures: 0,
                suspended: false,
                last_error: Some(cause.code() as i32),
                updated_at_ms: now_ms(),
            });
        }
        let mut record = self.read_unlocked(installation_id)?;
        if !cause.is_attributable() {
            return Ok(record
                .entries
                .iter()
                .find(|e| matches_entry(e, version, content_digest))
                .cloned()
                .unwrap_or_else(|| FaultVersionRecord {
                    version: version.unwrap_or_default().to_owned(),
                    content_digest,
                    consecutive_init_failures: 0,
                    suspended: false,
                    last_error: Some(cause.code() as i32),
                    updated_at_ms: now_ms(),
                }));
        }
        let threshold = if pending_first_use {
            UPDATE_CANDIDATE_FAILURE_THRESHOLD
        } else {
            NORMAL_INIT_FAILURE_THRESHOLD
        };
        let now = now_ms();
        let entry = if let Some(existing) = record
            .entries
            .iter_mut()
            .find(|e| matches_entry(e, version, content_digest))
        {
            if existing.version.is_empty()
                && let Some(v) = version
            {
                existing.version = v.to_owned();
            }
            existing.consecutive_init_failures =
                existing.consecutive_init_failures.saturating_add(1);
            if existing.consecutive_init_failures >= threshold {
                existing.suspended = true;
            }
            existing.last_error = Some(cause.code() as i32);
            existing.updated_at_ms = now;
            existing.clone()
        } else {
            let entry = FaultVersionRecord {
                version: version.unwrap_or_default().to_owned(),
                content_digest,
                consecutive_init_failures: 1,
                suspended: 1 >= threshold,
                last_error: Some(cause.code() as i32),
                updated_at_ms: now,
            };
            record.entries.push(entry.clone());
            if record.entries.len() > MAX_FAULT_VERSIONS {
                record.entries.sort_by_key(|e| e.updated_at_ms);
                let excess = record.entries.len() - MAX_FAULT_VERSIONS;
                record.entries.drain(0..excess);
            }
            entry
        };
        self.write_unlocked(&record)?;
        Ok(entry)
    }

    /// Clears ONLY the exact `(version, content_digest)` fault entry on successful init.
    pub(crate) fn record_init_success(
        &self,
        installation_id: &str,
        version: Option<&str>,
        content_digest: [u8; 32],
    ) -> Result<(), ErrorCode> {
        let guard = self.sync.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self.path_for(installation_id)?;
        if guard.removed.contains(installation_id) {
            return Ok(());
        }
        let mut record = self.read_unlocked(installation_id)?;
        let Some(existing) = record
            .entries
            .iter_mut()
            .find(|e| matches_entry(e, version, content_digest))
        else {
            return Ok(());
        };
        if existing.consecutive_init_failures == 0 && !existing.suspended {
            return Ok(());
        }
        existing.consecutive_init_failures = 0;
        existing.suspended = false;
        existing.last_error = None;
        existing.updated_at_ms = now_ms();
        self.write_unlocked(&record)
    }

    /// Approval starts a fresh series of initialization attempts. Prior
    /// failures still block execution until the user explicitly retries, but
    /// they are not failures of the newly reviewed installation attempt.
    pub(super) fn begin_reviewed_attempt(
        &self,
        installation_id: &str,
        digest: [u8; 32],
    ) -> Result<(), ErrorCode> {
        let guard = self.sync.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.removed.contains(installation_id) {
            return Err(ErrorCode::StaleHandle);
        }
        let mut record = self.read_unlocked(installation_id)?;
        let entry = record
            .entries
            .iter_mut()
            .find(|e| e.content_digest == digest && e.suspended)
            .ok_or(ErrorCode::StaleHandle)?;
        entry.consecutive_init_failures = 0;
        entry.updated_at_ms = now_ms();
        self.write_unlocked(&record)
    }

    /// Clears `suspended` for a single explicit user-triggered retry on this version.
    /// Keeps `consecutive_init_failures` clamped to `NORMAL_INIT_FAILURE_THRESHOLD - 1`
    /// so a failed manual retry immediately re-suspends on the first fault.
    pub(crate) fn prepare_manual_retry(
        &self,
        installation_id: &str,
        version: Option<&str>,
        content_digest: [u8; 32],
    ) -> Result<(), ErrorCode> {
        let guard = self.sync.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.removed.contains(installation_id) {
            return Err(ErrorCode::StaleHandle);
        }
        let mut record = self.read_unlocked(installation_id)?;
        if let Some(existing) = record
            .entries
            .iter_mut()
            .find(|e| matches_entry(e, version, content_digest))
        {
            existing.suspended = false;
            existing.consecutive_init_failures = existing
                .consecutive_init_failures
                .min(NORMAL_INIT_FAILURE_THRESHOLD.saturating_sub(1));
            existing.updated_at_ms = now_ms();
            self.write_unlocked(&record)?;
        }
        Ok(())
    }

    pub(crate) fn remove_installation(&self, installation_id: &str) -> Result<(), ErrorCode> {
        let mut guard = self.sync.lock().unwrap_or_else(PoisonError::into_inner);
        let path = self.path_for(installation_id)?;
        guard.mark_removed(installation_id);
        if let Err(err) = std::fs::remove_file(&path)
            && err.kind() != ErrorKind::NotFound
        {
            return Err(ErrorCode::IoError);
        }
        Ok(())
    }
}

fn matches_entry(
    entry: &FaultVersionRecord,
    version: Option<&str>,
    content_digest: [u8; 32],
) -> bool {
    if entry.content_digest != content_digest {
        return false;
    }
    match version {
        Some(v) => entry.version == v || entry.version.is_empty(),
        None => true,
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn symlinked_fault_record_fails_closed_without_overwrite() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("iris-fault-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("faults")).unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        let store = FaultStore::new(&root);
        let path = store.path_for(id).unwrap();
        let outside = root.join("outside.json");
        std::fs::write(&outside, b"{}").unwrap();
        symlink(&outside, &path).unwrap();
        assert_eq!(store.read(id), Err(ErrorCode::IoError));
        assert_eq!(
            store.record_init_failure(
                id,
                Some("1.0.0"),
                [1; 32],
                InitFailureCause::WasmFault(ErrorCode::BadState),
                false,
            ),
            Err(ErrorCode::IoError)
        );
        assert!(path.is_symlink());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn concurrent_rmw_serializes_updates_and_never_resurrects_removed_installation() {
        let root = std::env::temp_dir().join(format!(
            "iris-fault-store-race-{}-{}",
            std::process::id(),
            crate::instance::next_id().unwrap()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("faults")).unwrap();
        let id = "fedcba9876543210fedcba9876543210";
        let store = FaultStore::new(&root);
        let digest = [0x42; 32];

        // 1. 8 concurrent threads recording 5 failures each on shared `FaultStore` clones
        //    must accumulate exact `40` failures without lost read-modify-write updates.
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let s = store.clone();
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                for _ in 0..5 {
                    s.record_init_failure(
                        id,
                        Some("1.2.3"),
                        digest,
                        InitFailureCause::WasmFault(ErrorCode::BadState),
                        false,
                    )
                    .unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let state = store
            .version_state(id, Some("1.2.3"), digest)
            .unwrap()
            .unwrap();
        assert_eq!(state.consecutive_init_failures, 40);
        assert!(state.suspended);

        // 2. Once `remove_installation` runs on uninstall, late worker `record_init_failure` /
        //    `record_init_success` calls must NEVER resurrect `faults/<id>.json` on disk.
        let fault_path = store.path_for(id).unwrap();
        assert!(fault_path.exists());
        store.remove_installation(id).unwrap();
        assert!(!fault_path.exists());

        let late = store
            .record_init_failure(
                id,
                Some("1.2.3"),
                digest,
                InitFailureCause::WasmFault(ErrorCode::BadState),
                false,
            )
            .unwrap();
        assert!(!late.suspended);
        assert_eq!(late.consecutive_init_failures, 0);
        store
            .record_init_success(id, Some("1.2.3"), digest)
            .unwrap();
        assert!(
            !fault_path.exists(),
            "late fault updates after uninstall must never resurrect deleted fault file"
        );

        // Re-allowing the installation permits recording again.
        store.allow_installation(id);
        store
            .record_init_failure(
                id,
                Some("1.2.3"),
                digest,
                InitFailureCause::WasmFault(ErrorCode::BadState),
                true,
            )
            .unwrap();
        assert!(fault_path.exists());

        let _ = std::fs::remove_dir_all(&root);
    }
}
