//! Installation-owned state and exact credential buckets. All disk/vault work
//! runs in bounded tasks; a failed read is never treated as a missing database.
mod executor;
mod serial;
use super::{
    crypto::valid_identity,
    json_error,
    ledger::{Ledger, Resource},
};
pub(crate) use executor::StorageExecutor;
use iris_api::v2::{ErrorCode, Id};
use iris_base::net::http_client::HttpCancel;
use iris_core::bounded_json;
use iris_core::fs_util;
use iris_core::vault::CredentialVault;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const STATE_BYTES: usize = 1 << 20;
const VALUE_BYTES: usize = 48 << 10;
const STATE_KEYS: usize = 512;
const STATE_LIST_WIRE_BUDGET: usize = iris_api::v2::MESSAGE_LIMIT - 2048;
const STAGED_STATE_BYTES: usize = STATE_BYTES + 1024;
const STATE_LOCK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    schema: u32,
    installation: String,
    revision: Id,
    entries: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StagedRecord {
    schema: u32,
    installation: String,
    digest: String,
    base_revision: Id,
    record: Record,
}

pub(crate) struct Storage {
    owner: String,
    digest_hex: String,
    path: PathBuf,
    staged_path: PathBuf,
    staged_mode: AtomicBool,
    base_revision: Option<Id>,
    vault: CredentialVault,
    ledger: Ledger,
    serial: Arc<serial::Serial>,
}
impl Storage {
    #[cfg(test)]
    pub(crate) fn new(
        root: PathBuf,
        installation: String,
        vault: CredentialVault,
        ledger: Ledger,
    ) -> Result<Self, ErrorCode> {
        Self::new_with_staging(root, installation, [0u8; 32], vault, ledger, false)
    }

    pub(crate) fn new_with_staging(
        root: PathBuf,
        installation: String,
        digest: [u8; 32],
        vault: CredentialVault,
        ledger: Ledger,
        staged: bool,
    ) -> Result<Self, ErrorCode> {
        if !valid_identity(&installation) {
            return Err(ErrorCode::InvalidArgument);
        }
        let digest_hex = hex(&digest);
        let path = root.join(format!("{installation}.json"));
        let staged_filename = format!("{installation}.staged.{digest_hex}.json");
        let staged_path = root.join(&staged_filename);
        let mut base_revision = Some(Id(0));

        if root.try_exists().map_err(|_| ErrorCode::IoError)? {
            let _lock = lock_state(&path.with_extension("lock"))?;
            if staged {
                remove_staged_files_locked(&root, &installation, None)?;
                base_revision = read_record_from_path(&path, &installation)
                    .ok()
                    .map(|rec| rec.revision);
            } else {
                // Confirmed-mode open crash recovery: if a prior process committed
                // `installed/<id>.json` -> `Confirmed` for this exact digest and
                // crashed before promoting `<inst>.staged.<digest>.json`, promote now.
                if staged_path.try_exists().map_err(|_| ErrorCode::IoError)? {
                    let staged_rec =
                        read_staged_from_path(&staged_path, &installation, &digest_hex)?;
                    let confirmed = read_record_from_path(&path, &installation)?;
                    if confirmed.revision == staged_rec.base_revision {
                        let bytes = bounded_json::encode(&staged_rec.record, STATE_BYTES)
                            .map_err(json_error)?;
                        fs_util::atomic_write_private(&path, bytes)
                            .map_err(|_| ErrorCode::IoError)?;
                    }
                    if let Err(err) = std::fs::remove_file(&staged_path)
                        && err.kind() != ErrorKind::NotFound
                    {
                        return Err(ErrorCode::IoError);
                    }
                }
                remove_staged_files_locked(&root, &installation, None)?;
            }
        }
        Ok(Self {
            owner: installation,
            digest_hex,
            path,
            staged_path,
            staged_mode: AtomicBool::new(staged),
            base_revision,
            vault,
            ledger,
            serial: Arc::new(serial::Serial::default()),
        })
    }

    pub(crate) fn is_staged(&self) -> bool {
        self.staged_mode.load(Ordering::Acquire)
    }

    /// Verifies that any staged candidate file is well-formed and still matches
    /// the confirmed file's base revision BEFORE `confirm_update` commits on disk.
    pub(crate) fn verify_staged(&self) -> Result<(), ErrorCode> {
        let _lock = lock_state(&self.path.with_extension("lock"))?;
        if !self.staged_mode.load(Ordering::Acquire) {
            return Ok(());
        }
        if !self
            .staged_path
            .try_exists()
            .map_err(|_| ErrorCode::IoError)?
        {
            return Ok(());
        }
        let staged_rec = read_staged_from_path(&self.staged_path, &self.owner, &self.digest_hex)?;
        let confirmed = self.read_from(&self.path)?;
        if confirmed.revision != staged_rec.base_revision {
            return Err(ErrorCode::StaleHandle);
        }
        let _ = bounded_json::encode(&staged_rec.record, STATE_BYTES).map_err(json_error)?;
        Ok(())
    }

    /// Atomically commits any staged candidate init writes (`<inst_id>.staged.<digest>.json`)
    /// into the confirmed state file (`<inst_id>.json`) and exits staging mode.
    pub(crate) fn commit_staged(&self) -> Result<(), ErrorCode> {
        let _lock = lock_state(&self.path.with_extension("lock"))?;
        if !self.staged_mode.load(Ordering::Acquire) {
            return Ok(());
        }
        if self
            .staged_path
            .try_exists()
            .map_err(|_| ErrorCode::IoError)?
        {
            let staged_rec =
                read_staged_from_path(&self.staged_path, &self.owner, &self.digest_hex)?;
            let confirmed = self.read_from(&self.path)?;
            if confirmed.revision != staged_rec.base_revision {
                return Err(ErrorCode::StaleHandle);
            }
            let bytes =
                bounded_json::encode(&staged_rec.record, STATE_BYTES).map_err(json_error)?;
            fs_util::atomic_write_private(&self.path, bytes).map_err(|_| ErrorCode::IoError)?;
            if let Err(err) = std::fs::remove_file(&self.staged_path)
                && err.kind() != ErrorKind::NotFound
            {
                return Err(ErrorCode::IoError);
            }
        }
        self.staged_mode.store(false, Ordering::Release);
        Ok(())
    }

    /// Discards all staged candidate init state files (`<inst_id>.staged.*.json`)
    /// under `<inst_id>.lock` without touching the confirmed state file (`<inst_id>.json`).
    pub(crate) fn discard_staged_files(root: &Path, installation: &str) -> Result<(), ErrorCode> {
        if !valid_identity(installation) {
            return Err(ErrorCode::InvalidArgument);
        }
        if !root.try_exists().map_err(|_| ErrorCode::IoError)? {
            return Ok(());
        }
        let _lock = lock_state(&root.join(format!("{installation}.lock")))?;
        remove_staged_files_locked(root, installation, None)
    }

    pub(crate) fn owner(&self) -> &str {
        &self.owner
    }
    fn scope(&self) -> String {
        format!("plugin-v2.{}", self.owner)
    }
    fn read(&self) -> Result<Record, ErrorCode> {
        if self.staged_mode.load(Ordering::Acquire) {
            match fs_util::retry_sharing_violation(|| std::fs::File::open(&self.staged_path)) {
                Ok(file) => {
                    return decode_staged_record(file, &self.owner, &self.digest_hex)
                        .map(|s| s.record);
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(_) => return Err(ErrorCode::IoError),
            }
        }
        self.read_from(&self.path)
    }

    fn read_from(&self, path: &Path) -> Result<Record, ErrorCode> {
        read_record_from_path(path, &self.owner)
    }
    /// Host migration/startup workers may use the same typed operations as the
    /// guest executor. No UI or Wasm import may call these blocking methods.
    pub(crate) fn read_state(
        &self,
        key: &str,
        cancel: &HttpCancel,
    ) -> Result<(Option<String>, Id), ErrorCode> {
        validate_entry(key, None, VALUE_BYTES)?;
        let _memory = self
            .ledger
            .reserve(&self.owner, &[(Resource::HostBytes, 4 << 20)])?;
        check(cancel)?;
        let record = self.read()?;
        check(cancel)?;
        Ok((record.entries.get(key).cloned(), record.revision))
    }
    pub(crate) fn list_state(
        &self,
        prefix: Option<&str>,
        cancel: &HttpCancel,
    ) -> Result<(Vec<String>, bool), ErrorCode> {
        self.list_state_with_budget(prefix, STATE_LIST_WIRE_BUDGET, cancel)
    }
    pub(crate) fn list_state_with_budget(
        &self,
        prefix: Option<&str>,
        budget: usize,
        cancel: &HttpCancel,
    ) -> Result<(Vec<String>, bool), ErrorCode> {
        let prefix = prefix.unwrap_or("");
        validate_prefix(prefix)?;
        let _memory = self
            .ledger
            .reserve(&self.owner, &[(Resource::HostBytes, 4 << 20)])?;
        check(cancel)?;
        let record = self.read()?;
        check(cancel)?;
        let mut keys = Vec::new();
        let mut truncated = false;
        let mut used = 64usize;
        for key in record.entries.keys() {
            if !prefix.is_empty() && !key.starts_with(prefix) {
                continue;
            }
            let entry_cost = key.len() + 3;
            if used.saturating_add(entry_cost) > budget {
                truncated = true;
                break;
            }
            used += entry_cost;
            keys.push(key.clone());
        }
        Ok((keys, truncated))
    }
    pub(crate) fn write_state(
        &self,
        key: &str,
        value: Option<&str>,
        cancel: &HttpCancel,
    ) -> Result<Id, ErrorCode> {
        validate_entry(key, value, VALUE_BYTES)?;
        let _memory = self
            .ledger
            .reserve(&self.owner, &[(Resource::HostBytes, 4 << 20)])?;
        check(cancel)?;
        let _lock = lock_state(&self.path.with_extension("lock"))?;
        let mut record = self.read()?;
        match value {
            Some(value) => {
                record.entries.insert(key.into(), value.into());
            }
            None => {
                record.entries.remove(key);
            }
        }
        if record.entries.len() > STATE_KEYS {
            return Err(ErrorCode::QuotaExceeded);
        }
        record.revision = Id(record
            .revision
            .0
            .checked_add(1)
            .ok_or(ErrorCode::QuotaExceeded)?);
        let revision = record.revision;
        let bytes = bounded_json::encode(&record, STATE_BYTES).map_err(json_error)?;
        check(cancel)?;
        if self.staged_mode.load(Ordering::Acquire) {
            let base_revision = self.base_revision.ok_or(ErrorCode::IoError)?;
            let staged_rec = StagedRecord {
                schema: 1,
                installation: self.owner.clone(),
                digest: self.digest_hex.clone(),
                base_revision,
                record,
            };
            let staged_bytes =
                bounded_json::encode(&staged_rec, STAGED_STATE_BYTES).map_err(json_error)?;
            fs_util::atomic_write_private(&self.staged_path, staged_bytes)
                .map_err(|_| ErrorCode::IoError)?;
        } else {
            fs_util::atomic_write_private(&self.path, bytes).map_err(|_| ErrorCode::IoError)?;
        }
        // A cancel racing the atomic commit cannot undo a committed write.
        // The caller can read the current revision before retrying an edit.
        Ok(revision)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn lock_state(lock_path: &Path) -> Result<std::fs::File, ErrorCode> {
    fs_util::lock_file_with_timeout(lock_path, STATE_LOCK_TIMEOUT).map_err(|e| {
        if e.kind() == ErrorKind::WouldBlock {
            ErrorCode::Backpressure
        } else {
            ErrorCode::IoError
        }
    })
}

fn validate_record(record: &Record, owner: &str) -> Result<(), ErrorCode> {
    if record.schema != 1 || record.installation != owner || record.entries.len() > STATE_KEYS {
        return Err(ErrorCode::InvalidArgument);
    }
    for (key, value) in &record.entries {
        validate_entry(key, Some(value), VALUE_BYTES)?;
    }
    Ok(())
}

fn read_record_from_path(path: &Path, owner: &str) -> Result<Record, ErrorCode> {
    let file = match fs_util::retry_sharing_violation(|| std::fs::File::open(path)) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Ok(Record {
                schema: 1,
                installation: owner.to_owned(),
                revision: Id(0),
                entries: BTreeMap::new(),
            });
        }
        Err(_) => return Err(ErrorCode::IoError),
    };
    let initial_cap = file
        .metadata()
        .ok()
        .map(|m| (m.len() as usize).min(STATE_BYTES + 1))
        .unwrap_or(0);
    let mut bytes = Vec::with_capacity(initial_cap);
    file.take(STATE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ErrorCode::IoError)?;
    let record: Record = bounded_json::decode(&bytes, STATE_BYTES).map_err(json_error)?;
    validate_record(&record, owner)?;
    Ok(record)
}

fn read_staged_from_path(
    path: &Path,
    owner: &str,
    digest_hex: &str,
) -> Result<StagedRecord, ErrorCode> {
    let file = fs_util::retry_sharing_violation(|| std::fs::File::open(path))
        .map_err(|_| ErrorCode::IoError)?;
    decode_staged_record(file, owner, digest_hex)
}

fn decode_staged_record(
    file: std::fs::File,
    owner: &str,
    digest_hex: &str,
) -> Result<StagedRecord, ErrorCode> {
    let initial_cap = file
        .metadata()
        .ok()
        .map(|m| (m.len() as usize).min(STAGED_STATE_BYTES + 1))
        .unwrap_or(0);
    let mut bytes = Vec::with_capacity(initial_cap);
    file.take(STAGED_STATE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ErrorCode::IoError)?;
    let staged: StagedRecord =
        bounded_json::decode(&bytes, STAGED_STATE_BYTES).map_err(json_error)?;
    if staged.schema != 1 || staged.installation != owner || staged.digest != digest_hex {
        return Err(ErrorCode::InvalidArgument);
    }
    validate_record(&staged.record, owner)?;
    Ok(staged)
}

fn remove_staged_files_locked(
    root: &Path,
    installation: &str,
    keep_filename: Option<&str>,
) -> Result<(), ErrorCode> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(ErrorCode::IoError),
    };
    let prefix = format!("{installation}.staged.");
    let legacy = format!("{installation}.staged.json");
    for entry in entries {
        let entry = entry.map_err(|_| ErrorCode::IoError)?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if keep_filename == Some(name) {
            continue;
        }
        let is_staged = name == legacy || (name.starts_with(&prefix) && name.ends_with(".json"));
        if is_staged
            && let Err(err) = std::fs::remove_file(entry.path())
            && err.kind() != ErrorKind::NotFound
        {
            return Err(ErrorCode::IoError);
        }
    }
    Ok(())
}
fn validate_prefix(prefix: &str) -> Result<(), ErrorCode> {
    if prefix.len() > 128 || prefix.contains("..") {
        return Err(ErrorCode::InvalidArgument);
    }
    if !prefix
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}
fn json_string_encoded_len(value: &str) -> usize {
    let mut len = 2usize; // opening and closing quotes
    for &b in value.as_bytes() {
        len += match b {
            b'"' | b'\\' | 0x08 | 0x09 | 0x0a | 0x0c | 0x0d => 2,
            0x00..=0x1f => 6,
            _ => 1,
        };
    }
    len
}

fn validate_entry(key: &str, value: Option<&str>, max: usize) -> Result<(), ErrorCode> {
    if !iris_api::is_valid_id(key) || key.len() > 128 {
        return Err(ErrorCode::InvalidArgument);
    }
    if value.is_some_and(|v| v.len() > max || v.contains('\0')) {
        return Err(ErrorCode::QuotaExceeded);
    }
    if let Some(value) = value
        && json_string_encoded_len(value) > iris_api::v2::MESSAGE_LIMIT - 4096
    {
        return Err(ErrorCode::QuotaExceeded);
    }
    Ok(())
}
fn check(cancel: &HttpCancel) -> Result<(), ErrorCode> {
    if cancel.is_cancelled() {
        Err(ErrorCode::Cancelled)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
