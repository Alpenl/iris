//! Installation-owned state and exact credential buckets. All disk/vault work
//! runs in bounded tasks; a failed read is never treated as a missing database.
mod executor;
mod serial;
use super::{
    crypto::valid_identity,
    json_error,
    ledger::{Ledger, Reservation, Resource},
};
pub(crate) use executor::StorageExecutor;
use iris_api::v2::{ErrorCode, Id};
use iris_base::net::http_client::HttpCancel;
use iris_core::bounded_json;
use iris_core::fs_util::{self, FileStamp};
use iris_core::vault::CredentialVault;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::ErrorKind,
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
    // None matches only an absent source. A revision alone cannot authorize
    // replacing an existing file, including after a process restart.
    base_file: Option<[u8; 32]>,
    record: Record,
}

type SourceFile = (Vec<u8>, FileStamp);

#[derive(Clone, Copy)]
struct StateBase {
    revision: Id,
    file: [u8; 32],
    stamp: FileStamp,
}

fn state_digest(bytes: &[u8]) -> [u8; 32] {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .try_into()
        .expect("SHA-256 digest is 32 bytes")
}

impl StagedRecord {
    fn check_size(&self, envelope_bytes: usize) -> Result<(), ErrorCode> {
        // Compact entries never grow on re-encoding. Even with positional
        // input, the envelope's digest covers the record's four field names.
        if envelope_bytes > STATE_BYTES {
            crate::json_fits(&self.record, STATE_BYTES)?;
        }
        Ok(())
    }

    fn matches_base(&self, base: Option<&StateBase>) -> bool {
        self.base_revision == base.map_or(Id(0), |b| b.revision)
            && self.base_file == base.map(|b| b.file)
    }
}

struct StateFiles {
    digest: String,
    path: PathBuf,
    staged: PathBuf,
}

pub(crate) struct Storage {
    owner: String,
    files: StateFiles,
    staged_mode: AtomicBool,
    base: Option<Box<StateBase>>,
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
        let files = StateFiles::new(&root, &installation, digest)?;
        let mut base = None;
        if root.try_exists().map_err(|_| ErrorCode::IoError)? {
            let _lock = files.lock()?;
            if staged {
                base = files.baseline(&installation, None)?.map(Box::new);
                remove_staged_file(&files.staged)?;
            } else {
                files.apply(&installation, Stage::Recover, None)?;
            }
        }
        Ok(Self {
            owner: installation,
            files,
            staged_mode: AtomicBool::new(staged),
            base,
            vault,
            ledger,
            serial: Arc::new(serial::Serial::default()),
        })
    }

    pub(crate) fn is_staged(&self) -> bool {
        self.staged_mode.load(Ordering::Acquire)
    }

    /// Verifies that any staged candidate file is well-formed and still matches
    /// the confirmed source BEFORE `confirm_update` commits on disk.
    pub(crate) fn verify_staged(&self) -> Result<(), ErrorCode> {
        self.process_staged(Stage::Verify)
    }

    /// The installation is confirmed between these operations. Recheck both
    /// files under the state lock to include any intervening init writes.
    pub(crate) fn commit_staged(&self) -> Result<(), ErrorCode> {
        self.process_staged(Stage::Commit)
    }

    fn process_staged(&self, step: Stage) -> Result<(), ErrorCode> {
        let _lock = self.files.lock()?;
        if self.is_staged() {
            self.files.apply(&self.owner, step, self.base.as_deref())?;
            if matches!(step, Stage::Commit) {
                self.staged_mode.store(false, Ordering::Release);
            }
        }
        Ok(())
    }

    /// Finish a confirmed init interrupted between confirm_update and commit_staged.
    /// A rejected or unconfirmed candidate can discard only its own writes.
    pub(crate) fn recover_staged_file(
        root: &Path,
        installation: &str,
        digest: [u8; 32],
        confirmed: bool,
    ) -> Result<(), ErrorCode> {
        let files = StateFiles::new(root, installation, digest)?;
        if !root.try_exists().map_err(|_| ErrorCode::IoError)? {
            return Ok(());
        }
        let _lock = files.lock()?;
        if confirmed {
            files.apply(installation, Stage::Recover, None)
        } else {
            remove_staged_file(&files.staged)
        }
    }

    pub(crate) fn owner(&self) -> &str {
        &self.owner
    }
    fn scope(&self) -> String {
        format!("plugin-v2.{}", self.owner)
    }

    fn reserve_state(&self, cancel: &HttpCancel) -> Result<Reservation, ErrorCode> {
        let memory = self
            .ledger
            .reserve(&self.owner, &[(Resource::HostBytes, 4 << 20)])?;
        crate::check_cancelled(cancel)?;
        Ok(memory)
    }

    // Readers can cross a completed activation. Only an edit holds the
    // state lock and must bind its input and destination to the same base.
    fn read(&self, for_edit: bool) -> Result<(Record, Option<FileStamp>), ErrorCode> {
        let pending = self.is_staged();
        if pending && let Some((staged, stamp)) = self.files.candidate(&self.owner)? {
            if !staged.matches_base(self.base.as_deref()) {
                return Err(ErrorCode::StaleHandle);
            }
            return Ok((staged.record, Some(stamp)));
        }
        let (record, source) = self.files.confirmed(&self.owner)?;
        if !pending || !for_edit {
            return Ok((record, source.map(|(_, stamp)| stamp)));
        }
        // An intervening replacement must not seed a candidate for another base.
        match (self.base.as_deref(), source) {
            (None, None) => {}
            (Some(base), Some((bytes, stamp)))
                if stamp == base.stamp || state_digest(&bytes) == base.file => {}
            _ => return Err(ErrorCode::StaleHandle),
        }
        Ok((record, None))
    }

    /// Host migration/startup workers may use the same typed operations as the
    /// guest executor. No UI or Wasm import may call these blocking methods.
    pub(crate) fn read_state(
        &self,
        key: &str,
        cancel: &HttpCancel,
    ) -> Result<(Option<String>, Id), ErrorCode> {
        validate_entry(key, None, VALUE_BYTES)?;
        let _memory = self.reserve_state(cancel)?;
        let (mut record, _) = self.read(false)?;
        crate::check_cancelled(cancel)?;
        Ok((record.entries.remove(key), record.revision))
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
        let _memory = self.reserve_state(cancel)?;
        let (record, _) = self.read(false)?;
        crate::check_cancelled(cancel)?;
        let mut keys = Vec::new();
        let mut used = 64usize;
        for key in record.entries.into_keys() {
            if !key.starts_with(prefix) {
                continue;
            }
            let entry_cost = key.len() + 3;
            if used.saturating_add(entry_cost) > budget {
                return Ok((keys, true));
            }
            used += entry_cost;
            keys.push(key);
        }
        Ok((keys, false))
    }
    pub(crate) fn write_state(
        &self,
        key: &str,
        value: Option<&str>,
        cancel: &HttpCancel,
    ) -> Result<Id, ErrorCode> {
        validate_entry(key, value, VALUE_BYTES)?;
        let _memory = self.reserve_state(cancel)?;
        let _lock = self.files.lock()?;
        let (mut record, original) = self.read(true)?;
        if let Some(value) = value {
            record.entries.insert(key.into(), value.into());
        } else {
            record.entries.remove(key);
        }
        if record.entries.len() > STATE_KEYS {
            return Err(ErrorCode::QuotaExceeded);
        }
        let Id(previous) = record.revision;
        let revision = Id(previous.checked_add(1).ok_or(ErrorCode::QuotaExceeded)?);
        record.revision = revision;
        if self.is_staged() {
            let staged = StagedRecord {
                schema: 1,
                installation: self.owner.clone(),
                digest: self.files.digest.clone(),
                base_revision: self.base.as_ref().map_or(Id(0), |b| b.revision),
                base_file: self.base.as_ref().map(|b| b.file),
                record,
            };
            // Release any re-read source before allocating the envelope
            // so both fit within the operation's 4 MiB reservation.
            let base = self.files.baseline(&self.owner, self.base.as_deref())?;
            if !staged.matches_base(base.as_ref()) {
                return Err(ErrorCode::StaleHandle);
            }
            let bytes = bounded_json::encode(&staged, STAGED_STATE_BYTES).map_err(json_error)?;
            staged.check_size(bytes.len())?;
            crate::check_cancelled(cancel)?;
            fs_util::atomic_write_private_checked(&self.files.staged, bytes, || {
                self.files.unchanged(base.as_ref(), original.as_ref())
            })
            .map(drop)
        } else {
            let bytes = bounded_json::encode(&record, STATE_BYTES).map_err(json_error)?;
            crate::check_cancelled(cancel)?;
            fs_util::atomic_write_private_at(&self.files.path, bytes, original.as_ref())
        }
        .map_err(|_| ErrorCode::IoError)?;
        // A cancel racing the atomic commit cannot undo a committed write.
        // The caller can read the current revision before retrying an edit.
        Ok(revision)
    }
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

pub(crate) fn read_state_bytes(path: &Path, limit: usize) -> Result<Option<Vec<u8>>, ErrorCode> {
    fs_util::read_regular_file_bounded(path, limit).map_err(read_error)
}

fn read_error(err: std::io::Error) -> ErrorCode {
    match err.kind() {
        ErrorKind::InvalidData => ErrorCode::QuotaExceeded,
        _ => ErrorCode::IoError,
    }
}

#[derive(Clone, Copy)]
enum Stage {
    Verify,
    Commit,
    Recover,
}

impl StateFiles {
    fn new(root: &Path, owner: &str, digest: [u8; 32]) -> Result<Self, ErrorCode> {
        if !valid_identity(owner) {
            return Err(ErrorCode::InvalidArgument);
        }
        let digest = crate::hex_encode(&digest);
        Ok(Self {
            path: root.join(format!("{owner}.json")),
            staged: root.join(format!("{owner}.staged.{digest}.json")),
            digest,
        })
    }

    fn lock(&self) -> Result<std::fs::File, ErrorCode> {
        fs_util::lock_file_with_timeout(&self.path.with_extension("lock"), STATE_LOCK_TIMEOUT)
            .map_err(|e| match e.kind() {
                ErrorKind::WouldBlock => ErrorCode::Backpressure,
                _ => ErrorCode::IoError,
            })
    }

    fn confirmed(&self, owner: &str) -> Result<(Record, Option<SourceFile>), ErrorCode> {
        let Some((bytes, stamp)) =
            fs_util::read_stamped_file_bounded(&self.path, STATE_BYTES).map_err(read_error)?
        else {
            let empty = Record {
                schema: 1,
                installation: owner.to_owned(),
                revision: Id(0),
                entries: BTreeMap::new(),
            };
            return Ok((empty, None));
        };
        let record = bounded_json::decode(&bytes, STATE_BYTES).map_err(json_error)?;
        validate_record(&record, owner)?;
        Ok((record, Some((bytes, stamp))))
    }

    fn baseline(
        &self,
        owner: &str,
        known: Option<&StateBase>,
    ) -> Result<Option<StateBase>, ErrorCode> {
        // Reuse only a fully validated source whose identity still matches.
        if let Some(base) = known
            && FileStamp::read(&self.path).map_err(read_error)? == Some(base.stamp)
        {
            return Ok(Some(*base));
        }
        let (record, source) = self.confirmed(owner)?;
        Ok(source.map(|(bytes, stamp)| StateBase {
            revision: record.revision,
            file: state_digest(&bytes),
            stamp,
        }))
    }

    fn unchanged(
        &self,
        base: Option<&StateBase>,
        candidate: Option<&FileStamp>,
    ) -> std::io::Result<()> {
        FileStamp::verify(&self.path, base.map(|b| &b.stamp))?;
        FileStamp::verify(&self.staged, candidate)
    }

    fn candidate(&self, owner: &str) -> Result<Option<(StagedRecord, FileStamp)>, ErrorCode> {
        let Some((bytes, stamp)) =
            fs_util::read_stamped_file_bounded(&self.staged, STAGED_STATE_BYTES)
                .map_err(read_error)?
        else {
            return Ok(None);
        };
        let staged: StagedRecord =
            bounded_json::decode(&bytes, STAGED_STATE_BYTES).map_err(json_error)?;
        if staged.schema != 1
            || staged.installation != owner
            || staged.digest != self.digest
            || staged.record.revision <= staged.base_revision
        {
            return Err(ErrorCode::InvalidArgument);
        }
        validate_record(&staged.record, owner)?;
        staged.check_size(bytes.len())?;
        Ok(Some((staged, stamp)))
    }

    // Under the state lock, only recovery can discard a candidate
    // superseded by a newer confirmed revision (e.g. a crash before unlink).
    fn apply(&self, owner: &str, step: Stage, known: Option<&StateBase>) -> Result<(), ErrorCode> {
        let Some((staged, candidate)) = self.candidate(owner)? else {
            return Ok(());
        };
        if !matches!(step, Stage::Recover) && !staged.matches_base(known) {
            return Err(ErrorCode::StaleHandle);
        }
        let base = self.baseline(owner, known)?;
        let unchanged = || self.unchanged(base.as_ref(), Some(&candidate));
        if matches!(step, Stage::Recover)
            && base
                .as_ref()
                .is_some_and(|b| b.revision > staged.base_revision)
        {
            unchanged().map_err(|_| ErrorCode::IoError)?;
        } else if !staged.matches_base(base.as_ref()) {
            return Err(ErrorCode::StaleHandle);
        } else if matches!(step, Stage::Verify) {
            return unchanged().map_err(|_| ErrorCode::IoError);
        } else {
            let bytes = bounded_json::encode(&staged.record, STATE_BYTES).map_err(json_error)?;
            fs_util::atomic_write_private_checked(&self.path, bytes, unchanged)
                .map_err(|_| ErrorCode::IoError)?;
            FileStamp::verify(&self.staged, Some(&candidate)).map_err(|_| ErrorCode::IoError)?;
        }
        remove_staged_file(&self.staged)
    }
}

fn remove_staged_file(path: &Path) -> Result<(), ErrorCode> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(_) => Err(ErrorCode::IoError),
    }
}

/// Only a full wipe may remove every digest. The caller holds the state lock.
pub(crate) fn remove_staged_files_locked(root: &Path, installation: &str) -> Result<(), ErrorCode> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(ErrorCode::IoError),
    };
    let prefix = format!("{installation}.staged.");
    for entry in entries {
        let entry = entry.map_err(|_| ErrorCode::IoError)?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if name.starts_with(&prefix) && name.ends_with(".json") {
            remove_staged_file(&entry.path())?;
        }
    }
    Ok(())
}
fn validate_prefix(prefix: &str) -> Result<(), ErrorCode> {
    if prefix.len() > 128
        || prefix.contains("..")
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(())
}
fn validate_entry(key: &str, value: Option<&str>, max: usize) -> Result<(), ErrorCode> {
    if !iris_api::is_valid_id(key) {
        return Err(ErrorCode::InvalidArgument);
    }
    if let Some(value) = value {
        if value.len() > max || value.contains('\0') {
            return Err(ErrorCode::QuotaExceeded);
        }
        // Each input byte expands to at most six JSON bytes (plus both quotes).
        const LIMIT: usize = iris_api::v2::MESSAGE_LIMIT - 4096;
        if value.len() > (LIMIT - 2) / 6 {
            crate::json_fits(value, LIMIT)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
