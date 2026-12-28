//! Explicit, user-confirmed configuration & data inheritance for portable mode (#366).
//!
//! When Iris runs in portable mode (`portable_data/`), this module detects whether the
//! portable directory is fresh/uninitialized while the platform's standard user data
//! directory (`fs_util::standard_data_dir()`) already holds Iris configuration or data.
//!
//! ## Safety & Fail-Closed Guarantees
//! - **Never silent**: detection is strictly read-only; copying only runs on explicit user
//!   confirmation.
//! - **Source untouched**: the standard data directory is opened read-only and never modified,
//!   deleted, or locked for writing.
//! - **Strict allowlist**: only known user configuration and media-data files are eligible;
//!   transient caches, logs, locks, swap/temp files, `startup-health.json`, OS credential
//!   indexes (`credential_index.json`), and installation-ID-scoped plugin runtime directories
//!   (`plugins-v2/`, `plugin-v2-state/`, `plugin-v2-temp/`, `updates/`) are never copied.
//! - **Symlink / reparse & traversal resistance**: symlinks and Windows reparse points on
//!   source/target roots or target files fail closed; symlinked source files are strictly
//!   skipped without following.
//! - **All-or-nothing validation**: every eligible regular source file is read with strict
//!   byte bounds and validated against its canonical parser BEFORE a single byte is written
//!   to `portable_data/`. Unreadable or corrupt sources abort with zero writes.

mod recovery;
pub use recovery::recover_before_load;

use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::bookmarks::{LocationStore, MAX_LOCATIONS_JSON_BYTES};
use crate::bounded_json;
use crate::fs_util;
use crate::keymap::{Keymap, MAX_KEYMAP_JSON_BYTES};
use crate::preset::{MAX_PRESETS_FILE_BYTES, PresetManager};
use crate::profile_restore::{self, Original};
use crate::settings::{MAX_SETTINGS_FILE_BYTES, Settings};
use crate::store::{
    MAX_ANNOTATIONS_FILE_BYTES, MAX_FOLDER_SKIPS_FILE_BYTES, MAX_QUEUE_BYTES,
    MAX_RECENT_FILE_BYTES, MAX_RECORDS_FILE_BYTES, Store, validate_annotations_json_bytes,
    validate_folder_skips_json_bytes, validate_queue_json_bytes, validate_recent_tsv_bytes,
    validate_records_tsv_bytes,
};

pub use crate::profile_restore::{PORTABLE_IMPORT_STATE_FILE, PortableProfileFile};

const PORTABLE_IMPORT_STATE_VERSION: u32 = 1;
const MAX_STATE_FILE_BYTES: usize = 4096;

impl PortableProfileFile {
    pub const fn max_bytes(self) -> usize {
        match self {
            Self::Settings => MAX_SETTINGS_FILE_BYTES,
            Self::Keymap => MAX_KEYMAP_JSON_BYTES,
            Self::Presets => MAX_PRESETS_FILE_BYTES,
            Self::Bookmarks => MAX_LOCATIONS_JSON_BYTES,
            Self::Records => MAX_RECORDS_FILE_BYTES,
            Self::Recent => MAX_RECENT_FILE_BYTES,
            Self::Queue => MAX_QUEUE_BYTES,
            Self::Annotations => MAX_ANNOTATIONS_FILE_BYTES,
            Self::FolderSkips => MAX_FOLDER_SKIPS_FILE_BYTES,
        }
    }

    fn validate_bytes(self, bytes: &[u8]) -> Result<(), String> {
        match self {
            Self::Settings => Settings::validate_persisted_bytes(bytes),
            Self::Keymap => Keymap::validate_persisted_bytes(bytes),
            Self::Presets => PresetManager::validate_persisted_bytes(bytes),
            Self::Bookmarks => LocationStore::validate_persisted_bytes(bytes),
            Self::Records => validate_records_tsv_bytes(bytes),
            Self::Recent => validate_recent_tsv_bytes(bytes),
            Self::Queue => validate_queue_json_bytes(bytes),
            Self::Annotations => validate_annotations_json_bytes(bytes),
            Self::FolderSkips => validate_folder_skips_json_bytes(bytes),
        }
    }
}

/// Persisted outcome recorded in `portable-import.json` so the startup prompt
/// never reappears after the user makes an explicit choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortableImportDecision {
    Imported,
    Declined,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PortableImportStateRecord {
    version: u32,
    status: PortableImportDecision,
}

/// Read-only summary of standard-directory config available to copy into `portable_data/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortableImportCandidate {
    pub source_dir: PathBuf,
    pub target_dir: PathBuf,
    pub available_files: Vec<PortableProfileFile>,
    pub target_has_existing_data: bool,
}

/// Summary returned after an atomic portable profile copy commits cleanly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortableImportReport {
    pub copied_files: Vec<PortableProfileFile>,
    /// Eligible filenames present in `source_dir` that were skipped because they
    /// are symlinks or Windows reparse points.
    pub skipped_symlinks: Vec<PortableProfileFile>,
}

/// Structured fail-closed error returned during portable profile import or decline recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortableImportError {
    NotPortableMode,
    SameDirectory,
    UnsafeDirectory(&'static str),
    SourceNotFound,
    NothingToImport,
    ConfirmationChanged(PortableImportCandidate),
    PendingProfileRestore(&'static str),
    TargetWriteBlocked(Vec<&'static str>),
    UnsafeTargetEntry(&'static str),
    UnreadableSource { file: &'static str, detail: String },
    InvalidSourceFile { file: &'static str, reason: String },
    RollbackIncomplete(Vec<&'static str>),
    Io(String),
}

impl PortableImportError {
    /// Live windows must not save stale configuration over a failed target,
    /// even if the user repairs it before the next save.
    pub fn blocked_targets(&self) -> &[&'static str] {
        match self {
            Self::UnsafeTargetEntry(name) => std::slice::from_ref(name),
            Self::TargetWriteBlocked(files) | Self::RollbackIncomplete(files) => files,
            _ => &[],
        }
    }
}

impl fmt::Display for PortableImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotPortableMode => f.write_str("Iris is not running in portable mode"),
            Self::SameDirectory => {
                f.write_str("source and portable directories resolve to the same folder")
            }
            Self::UnsafeDirectory(role) => {
                write!(f, "{role} directory is not a safe regular directory")
            }
            Self::SourceNotFound => f.write_str("standard configuration directory was not found"),
            Self::NothingToImport => {
                f.write_str("no eligible configuration or data files were found to import")
            }
            Self::ConfirmationChanged(_) => {
                write!(f, "portable import files or overwrite requirements changed")
            }
            Self::PendingProfileRestore(role) => {
                write!(f, "{role} directory has an incomplete profile restore")
            }
            Self::TargetWriteBlocked(files) => {
                write!(
                    f,
                    "target portable files are write-blocked: {}",
                    files.join(", ")
                )
            }
            Self::UnsafeTargetEntry(file) => {
                write!(f, "target entry {file} is not a regular file")
            }
            Self::UnreadableSource { file, detail } => {
                write!(f, "failed reading source {file}: {detail}")
            }
            Self::InvalidSourceFile { file, reason } => {
                write!(f, "source {file} failed validation: {reason}")
            }
            Self::RollbackIncomplete(files) => {
                write!(
                    f,
                    "import failed and could not roll back {}",
                    files.join(", ")
                )
            }
            Self::Io(detail) => write!(f, "portable import I/O error: {detail}"),
        }
    }
}

impl std::error::Error for PortableImportError {}

fn io_error(err: io::Error) -> PortableImportError {
    PortableImportError::Io(err.kind().to_string())
}

fn has_parent_dir_component(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::ParentDir))
}

fn validate_real_dir(dir: &Path, role: &'static str) -> Result<(), PortableImportError> {
    if dir.as_os_str().is_empty() || has_parent_dir_component(dir) {
        return Err(PortableImportError::UnsafeDirectory(role));
    }
    let meta = match fs_util::retry_sharing_violation(|| std::fs::symlink_metadata(dir)) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound && role == "source" => {
            return Err(PortableImportError::SourceNotFound);
        }
        Err(err) => return Err(io_error(err)),
    };
    if fs_util::is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
        return Err(PortableImportError::UnsafeDirectory(role));
    }
    Ok(())
}

fn dirs_are_same(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn safe_child_path(dir: &Path, file_name: &'static str) -> Result<PathBuf, PortableImportError> {
    let rel = Path::new(file_name);
    let mut comps = rel.components();
    let valid = matches!(comps.next(), Some(Component::Normal(_)))
        && comps.next().is_none()
        && !file_name.contains(['/', '\\', '\0']);
    if !valid {
        return Err(PortableImportError::UnsafeTargetEntry(file_name));
    }
    Ok(dir.join(rel))
}

fn path_exists_any(path: &Path) -> io::Result<bool> {
    match fs_util::retry_sharing_violation(|| std::fs::symlink_metadata(path)) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Returns `true` when `target_dir` is a fresh, uninitialized portable directory:
/// - `target_dir` is a real non-symlink directory;
/// - no `portable-import.json` decision marker exists (fail-closed if unreadable);
/// - none of the eligible user config/data files exist (fail-closed if unreadable);
/// - neither a backup restore nor a portable import journal is pending.
///
/// Runtime startup artifacts (`.iris-instance.lock`, `logs/`, `startup-health.json`,
/// `records.lock`, `.iris-profile-restore.lock`, bundled `plugins-v2/`) do not mark a
/// portable directory as initialized.
pub fn is_portable_dir_fresh(target_dir: &Path) -> bool {
    if validate_real_dir(target_dir, "target").is_err() {
        return false;
    }
    let state_path = target_dir.join(PORTABLE_IMPORT_STATE_FILE);
    if !matches!(path_exists_any(&state_path), Ok(false)) {
        return false;
    }
    if !matches!(
        profile_restore::pending(&target_dir.join("settings.conf")),
        Ok(false)
    ) {
        return false;
    }
    for file in PortableProfileFile::ALL {
        let path = target_dir.join(file.file_name());
        if !matches!(path_exists_any(&path), Ok(false)) {
            return false;
        }
    }
    true
}

/// Inspects `source_dir` and `target_dir` read-only to check whether eligible user
/// config/data files exist in `source_dir` for manual or startup import into `target_dir`.
pub fn probe_portable_import_in(
    source_dir: &Path,
    target_dir: &Path,
) -> Option<PortableImportCandidate> {
    validate_real_dir(source_dir, "source").ok()?;
    validate_real_dir(target_dir, "target").ok()?;
    if dirs_are_same(source_dir, target_dir) {
        return None;
    }
    if !matches!(
        profile_restore::pending(&source_dir.join("settings.conf")),
        Ok(false)
    ) {
        return None;
    }
    let candidate = inspect_candidate(source_dir, target_dir);
    (!candidate.available_files.is_empty()).then_some(candidate)
}

fn inspect_candidate(source_dir: &Path, target_dir: &Path) -> PortableImportCandidate {
    let mut available_files = Vec::new();
    for file in PortableProfileFile::ALL {
        let path = source_dir.join(file.file_name());
        if let Ok(meta) = fs_util::retry_sharing_violation(|| std::fs::symlink_metadata(&path))
            && !fs_util::is_symlink_or_reparse(&meta)
            && meta.file_type().is_file()
        {
            available_files.push(file);
        }
    }
    let target_has_existing_data = PortableProfileFile::ALL.iter().any(|file| {
        !matches!(
            path_exists_any(&target_dir.join(file.file_name())),
            Ok(false)
        )
    });
    PortableImportCandidate {
        source_dir: source_dir.to_path_buf(),
        target_dir: target_dir.to_path_buf(),
        available_files,
        target_has_existing_data,
    }
}

/// Startup prompt check for explicit directories: returns `Some` only when `target_dir`
/// is fresh/uninitialized AND `source_dir` contains eligible Iris config/data files.
pub fn detect_startup_import_in(
    source_dir: &Path,
    target_dir: &Path,
) -> Option<PortableImportCandidate> {
    if !is_portable_dir_fresh(target_dir) {
        return None;
    }
    probe_portable_import_in(source_dir, target_dir)
        .filter(|candidate| !candidate.target_has_existing_data)
}

/// Production startup prompt detection using active `portable_data_dir()` and
/// platform `standard_data_dir()`.
pub fn detect_startup_import() -> Option<PortableImportCandidate> {
    let target = fs_util::portable_data_dir()?;
    let source = fs_util::standard_data_dir()?;
    detect_startup_import_in(&source, &target)
}

/// Production Settings -> General manual import availability probe using active
/// `portable_data_dir()` and platform `standard_data_dir()`.
pub fn probe_manual_import() -> Option<PortableImportCandidate> {
    let target = fs_util::portable_data_dir()?;
    let source = fs_util::standard_data_dir()?;
    probe_portable_import_in(&source, &target)
}

fn read_target(
    dir: &Path,
    name: &'static str,
    limit: usize,
) -> Result<(PathBuf, Option<Original>), PortableImportError> {
    let path = safe_child_path(dir, name)?;
    if profile_restore::overlaps_override(&path, name).map_err(io_error)? {
        return Err(PortableImportError::TargetWriteBlocked(vec![name]));
    }
    let original =
        fs_util::read_stamped_file_bounded(&path, limit).map_err(|err| match err.kind() {
            io::ErrorKind::InvalidInput | io::ErrorKind::IsADirectory => {
                PortableImportError::UnsafeTargetEntry(name)
            }
            _ => PortableImportError::TargetWriteBlocked(vec![name]),
        })?;
    Ok((path, original))
}

/// Records an explicit portable import decision (`Imported` or `Declined`) atomically
/// inside `target_dir/portable-import.json`.
pub fn record_portable_import_decision_in(
    target_dir: &Path,
    status: PortableImportDecision,
) -> Result<(), PortableImportError> {
    validate_real_dir(target_dir, "target")?;
    let (path, original) =
        read_target(target_dir, PORTABLE_IMPORT_STATE_FILE, MAX_STATE_FILE_BYTES)?;
    if let Some((bytes, stamp)) = &original {
        let previous =
            bounded_json::decode::<PortableImportStateRecord>(bytes, MAX_STATE_FILE_BYTES)
                .ok()
                .filter(|record| record.version == PORTABLE_IMPORT_STATE_VERSION)
                .ok_or_else(|| {
                    PortableImportError::TargetWriteBlocked(vec![PORTABLE_IMPORT_STATE_FILE])
                })?;
        if previous.status == status {
            return fs_util::FileStamp::verify(&path, Some(stamp)).map_err(io_error);
        }
    }
    let record = PortableImportStateRecord {
        version: PORTABLE_IMPORT_STATE_VERSION,
        status,
    };
    let bytes = bounded_json::encode(&record, MAX_STATE_FILE_BYTES)
        .map_err(|err| PortableImportError::Io(err.to_string()))?;
    fs_util::atomic_write_at(&path, &bytes, original.as_ref().map(|(_, stamp)| stamp))
        .map(drop)
        .map_err(io_error)
}

struct TargetBackup {
    file: PortableProfileFile,
    path: PathBuf,
    original: Option<Original>,
    payload: Vec<u8>,
}

/// Retain explicit choices from the locked portable profile. A fresh profile
/// inherits the source's choices, including any opt-outs. Both files have
/// passed settings validation. Keep unrelated source lines byte-for-byte.
fn retain_telemetry_preferences(payload: &mut Vec<u8>, original: &[u8]) -> Result<(), String> {
    fn preference<'a>(text: &'a str, key: &str) -> Option<&'a str> {
        text.lines().rev().find_map(|line| {
            let (name, value) = line.split_once('=')?;
            (name.trim() == key).then(|| value.trim())
        })
    }

    let local = std::str::from_utf8(original).map_err(|err| err.to_string())?;
    let source = std::str::from_utf8(payload).map_err(|err| err.to_string())?;
    let mut replacements = Vec::new();
    for key in ["telemetry_enabled", "telemetry_errors"] {
        if let Some(value) = preference(local, key)
            && preference(source, key) != Some(value)
        {
            replacements.push((key, value));
        }
    }
    if replacements.is_empty() {
        return Ok(());
    }
    let mut merged = String::with_capacity(source.len());
    for line in source.split_inclusive('\n') {
        if let Some((name, _)) = line.split_once('=')
            && replacements.iter().any(|(key, _)| *key == name.trim())
        {
            continue;
        }
        merged.push_str(line);
    }
    if !merged.is_empty() && !merged.ends_with('\n') {
        merged.push('\n');
    }
    for (key, value) in replacements {
        merged.push_str(&format!("{key} = {value}\n"));
    }
    Settings::validate_persisted_bytes(merged.as_bytes())?;
    *payload = merged.into_bytes();
    Ok(())
}

/// Copies only the files shown in the confirmed candidate, leaving the source untouched.
/// A new file or an unconfirmed overwrite requires a new confirmation before installation.
///
/// - Rejects symlinked/reparse root directories, path traversal, identical directories,
///   and pending profile restore journals.
/// - Skips non-allowlisted items (logs, caches, locks, swap/temp files, credentials,
///   plugin packages/state) and skips symlinked source files without following them.
/// - Validates every present eligible source file in memory BEFORE writing anything
///   to `target_dir` (fail-closed on unreadable/corrupt/oversized source files).
/// - Refuses to overwrite any target file listed in `blocked_target_files` or any
///   non-regular/symlinked target entry.
/// - Uses atomic writes under target store locks and rolls back prior writes if a
///   subsequent write fails. Updates the live target store only after commit.
pub fn copy_portable_profile_in(
    candidate: &PortableImportCandidate,
    blocked_target_files: &[&'static str],
    target_store: &mut Store,
    retire_peer_edits: impl FnOnce(&[PortableProfileFile]),
) -> Result<PortableImportReport, PortableImportError> {
    let source_dir = &candidate.source_dir;
    let target_dir = &candidate.target_dir;
    validate_real_dir(source_dir, "source")?;
    validate_real_dir(target_dir, "target")?;
    if dirs_are_same(source_dir, target_dir) {
        return Err(PortableImportError::SameDirectory);
    }
    if !matches!(
        profile_restore::pending(&source_dir.join("settings.conf")),
        Ok(false)
    ) {
        return Err(PortableImportError::PendingProfileRestore("source"));
    }
    if !matches!(
        profile_restore::pending(&target_dir.join("settings.conf")),
        Ok(false)
    ) {
        return Err(PortableImportError::PendingProfileRestore("target"));
    }

    // Phase 1: Read and validate ALL eligible source files into memory strictly read-only.
    let mut staged: Vec<(PortableProfileFile, Vec<u8>)> = Vec::new();
    let mut skipped_symlinks: Vec<PortableProfileFile> = Vec::new();

    for file in PortableProfileFile::ALL {
        let name = file.file_name();
        let src_path = safe_child_path(source_dir, name)?;
        let meta = match fs_util::retry_sharing_violation(|| std::fs::symlink_metadata(&src_path)) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(PortableImportError::UnreadableSource {
                    file: name,
                    detail: err.kind().to_string(),
                });
            }
        };
        if fs_util::is_symlink_or_reparse(&meta) {
            skipped_symlinks.push(file);
            continue;
        }
        if !meta.file_type().is_file() {
            return Err(PortableImportError::UnreadableSource {
                file: name,
                detail: "source entry is not a regular file".into(),
            });
        }

        let opened = match fs_util::open_regular_file(&src_path) {
            Ok(Some(handle)) => handle,
            Ok(None) => continue,
            Err(err) if err.kind() == io::ErrorKind::InvalidInput => {
                // Target turned into a symlink/reparse point between metadata check and open.
                skipped_symlinks.push(file);
                continue;
            }
            Err(err) => {
                return Err(PortableImportError::UnreadableSource {
                    file: name,
                    detail: err.kind().to_string(),
                });
            }
        };

        let bytes = fs_util::read_file_bounded(&opened, file.max_bytes()).map_err(|err| {
            PortableImportError::UnreadableSource {
                file: name,
                detail: if err.kind() == io::ErrorKind::InvalidData {
                    "file exceeds maximum size limit".into()
                } else {
                    err.kind().to_string()
                },
            }
        })?;
        file.validate_bytes(&bytes)
            .map_err(|reason| PortableImportError::InvalidSourceFile { file: name, reason })?;
        staged.push((file, bytes));
    }

    if staged.is_empty() {
        return Err(PortableImportError::NothingToImport);
    }

    // Phase 2: Fail-closed preflight against write-blocked target stores BEFORE acquiring locks/writing.
    let blocked: Vec<&'static str> = staged
        .iter()
        .map(|(file, _)| file.file_name())
        .filter(|name| blocked_target_files.contains(name))
        .collect();
    if !blocked.is_empty() {
        return Err(PortableImportError::TargetWriteBlocked(blocked));
    }

    // Phase 3: Acquire target-only locks in fixed deterministic order (source is never locked).
    let _profile_lock =
        profile_restore::lock(&target_dir.join("settings.conf")).map_err(io_error)?;
    if !matches!(
        profile_restore::pending(&target_dir.join("settings.conf")),
        Ok(false)
    ) {
        return Err(PortableImportError::PendingProfileRestore("target"));
    }
    let store_locks =
        recovery::lock_stores(target_dir, |file| staged.iter().any(|(f, _)| *f == file))
            .map_err(io_error)?;

    // Phase 4: Verify destination paths are safe and snapshot any existing originals for rollback.
    // Fail closed if an existing destination file is unreadable, non-regular, or corrupt on disk.
    let mut plan = Vec::with_capacity(staged.len());
    for (file, mut payload) in staged {
        let name = file.file_name();
        let (dst_path, original) = read_target(target_dir, name, file.max_bytes())?;
        if let Some((bytes, _)) = &original {
            file.validate_bytes(bytes)
                .map_err(|_| PortableImportError::TargetWriteBlocked(vec![name]))?;
            if file == PortableProfileFile::Settings {
                retain_telemetry_preferences(&mut payload, bytes).map_err(|reason| {
                    PortableImportError::InvalidSourceFile { file: name, reason }
                })?;
            }
        }
        plan.push(TargetBackup {
            file,
            path: dst_path,
            original,
            payload,
        });
    }

    // A sibling may have saved progress while the confirmation was open. Compare
    // the locked originals that install will verify, including files created since
    // the probe. Identical files do not require an overwrite.
    let copied_files: Vec<_> = plan.iter().map(|item| item.file).collect();
    let overwrite = plan.iter().any(|item| {
        item.original
            .as_ref()
            .is_some_and(|(bytes, _)| bytes != &item.payload)
    });
    if copied_files != candidate.available_files
        || (overwrite && !candidate.target_has_existing_data)
    {
        return Err(PortableImportError::ConfirmationChanged(
            PortableImportCandidate {
                available_files: copied_files,
                target_has_existing_data: candidate.target_has_existing_data || overwrite,
                ..candidate.clone()
            },
        ));
    }

    // Phase 5: Commit only after all installed bytes have been verified.
    recovery::install(target_dir, &plan)?;
    drop(plan);

    // Retire queued progress before releasing records.lock. A worker waiting
    // for that lock must never replay pre-import edits into the new records.
    let records = copied_files.contains(&PortableProfileFile::Records);
    let recent = copied_files.contains(&PortableProfileFile::Recent);
    if records || recent {
        // Peer workers can also be waiting on records.lock. Invalidate only
        // their replaced edits here. All peer I/O happens after unlock.
        retire_peer_edits(&copied_files);
        target_store.reload_imported_history(target_dir, records, recent);
    }
    // A queued background read can take annotations.lock as soon as we
    // release it, causing a nonblocking refresh to miss the import entirely.
    if copied_files.contains(&PortableProfileFile::Annotations) {
        target_store.reload_imported_annotations(target_dir);
    }
    drop(store_locks);
    if let Err(err) =
        record_portable_import_decision_in(target_dir, PortableImportDecision::Imported)
    {
        log::warn!("recording portable-import.json after successful import failed: {err}");
    }

    Ok(PortableImportReport {
        copied_files,
        skipped_symlinks,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};

    use crate::bookmarks::{LocationStore, PinnedBookmark};
    use crate::catalog::{PlayQueue, QueueItem, QueueOrder};
    use crate::keymap::{Keymap, KeymapScheme};
    use crate::library::Kind;
    use crate::media_uri::MediaUri;
    use crate::preset::{PresetManager, WorkspacePreset};
    use crate::settings::{Settings, WindowFrame};
    use crate::store::{FolderSkip, QueueStore, Store};
    use crate::test_util::TestDir;

    use super::{
        PORTABLE_IMPORT_STATE_FILE, PortableImportDecision, PortableImportError,
        PortableProfileFile, copy_portable_profile_in, detect_startup_import_in,
        is_portable_dir_fresh, probe_portable_import_in, record_portable_import_decision_in,
    };

    fn copy_without_peers(
        source: &Path,
        target: &Path,
        blocked: &[&'static str],
    ) -> Result<super::PortableImportReport, PortableImportError> {
        let candidate = super::inspect_candidate(source, target);
        copy_portable_profile_in(&candidate, blocked, &mut Store::default(), |_| {})
    }

    fn populate_standard_profile(dir: &Path) {
        let settings = Settings {
            theme_id: "daylight".into(),
            window_frame: WindowFrame::Frameless,
            sub_scale: 1.35,
            ..Settings::default()
        };
        settings.save_to(&dir.join("settings.conf")).unwrap();

        let mut km = Keymap::default();
        km.scheme = KeymapScheme::Iina;
        km.overrides.insert("play_pause".into(), "p".into());
        km.save_to(&dir.join("keymap.json")).unwrap();

        let mut presets = PresetManager::load_from(&dir.join("presets.json"));
        let custom = WorkspacePreset {
            id: "desk".into(),
            name: "Desk".into(),
            description: "Custom".into(),
            origin: crate::preset::PresetOrigin::Custom,
            layout: None,
            playback: None,
            plugins: None,
            open_source: None,
        };
        presets.save_custom(custom).unwrap();

        let mut loc = LocationStore::load_from(&dir.join("locations.json"));
        loc.add_bookmark(PinnedBookmark {
            id: "bm-1".into(),
            name: "Movies".into(),
            uri: MediaUri::Local(PathBuf::from("/media/movies")),
            folder_id: None,
        })
        .unwrap();

        let mut store = Store::load_from_dir(dir);
        let clip = MediaUri::parse("https://example.com/clip.mp4");
        store.toggle_favorite(&clip);
        store.remember(&clip, 42.5, 120.0, false);
        store.push_recent_with_title(&clip, Some("Clip One"));
        store.save();

        let mut queue = PlayQueue::new();
        queue.set_order(QueueOrder::RepeatAll);
        queue.push(QueueItem::new(clip.clone(), "Clip One", Kind::Video));
        let mut qstore = QueueStore::load_from(&dir.join("queue.json"));
        qstore.sync_from_queue(&queue).unwrap();

        let skip_folder = dir.join("ShowFolder");
        fs::create_dir_all(&skip_folder).unwrap();
        let abs_skip = fs::canonicalize(&skip_folder).unwrap();
        store
            .save_folder_skip(
                &abs_skip,
                FolderSkip::default(),
                FolderSkip {
                    intro_seconds: 85,
                    outro_seconds: 90,
                },
            )
            .unwrap();
        fs::remove_dir_all(&skip_folder).unwrap();

        let ann = serde_json::json!({
            "https://example.com/clip.mp4": {
                "rating": 4,
                "color": "blue",
                "rejected": false,
                "markers": {}
            }
        });
        fs::write(dir.join("annotations.json"), ann.to_string()).unwrap();

        // Remove lock files created by test fixture helpers so source snapshot tests start clean.
        for lock in [
            ".iris-profile-restore.lock",
            "records.lock",
            "queue.lock",
            "folder-skips.lock",
        ] {
            let _ = fs::remove_file(dir.join(lock));
        }
    }

    fn snapshot_dir_files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut map = BTreeMap::new();
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            let meta = fs::symlink_metadata(entry.path()).unwrap();
            if meta.file_type().is_file() {
                map.insert(name, fs::read(entry.path()).unwrap());
            } else {
                map.insert(name, b"<non-file>".to_vec());
            }
        }
        map
    }

    fn interrupted_copy(root: &Path, step: &str, expected: i32) {
        let (_, test) = concat!(module_path!(), "::portable_copy_worker")
            .split_once("::")
            .unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env("IRIS_TEST_PORTABLE_ROOT", root)
            .env("IRIS_TEST_PORTABLE_STOP", step)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(expected),
            "{step}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn portable_copy_worker() {
        let Some(root) = std::env::var_os("IRIS_TEST_PORTABLE_ROOT") else {
            return;
        };
        let root = PathBuf::from(root);
        assert_eq!(root.parent(), Some(std::env::temp_dir().as_path()));
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("iris-portable-crash-")
        );
        let target = root.join("portable_data");
        let step = std::env::var("IRIS_TEST_PORTABLE_STOP").unwrap();
        if step.starts_with("install:") {
            copy_without_peers(&root.join("standard"), &target, &[]).unwrap();
            panic!("missing install checkpoint");
        }
        let settings = target.join("settings.conf");
        let lock = crate::profile_restore::lock(&settings).unwrap();
        let result = super::recover_before_load(&settings, &lock);
        if step == "blocked" {
            assert!(result.is_err());
        } else {
            result.unwrap();
            assert_eq!(step, "restart");
        }
    }

    #[test]
    fn interrupted_portable_import_restores_each_slot_before_reprompt() {
        for existing in [false, true] {
            let root = TestDir::new("portable-crash");
            let source = root.join("standard");
            fs::create_dir(&source).unwrap();
            populate_standard_profile(&source);
            let before = snapshot_dir_files(&source);
            let target = root.join("portable_data");
            fs::create_dir(&target).unwrap();
            // Preserve both the exact original bytes and the difference between
            // a missing file and an empty one.
            if existing {
                fs::write(
                    target.join("settings.conf"),
                    b"# preserved\r\nprivacy_mode = true\r\n",
                )
                .unwrap();
                fs::write(target.join("records.tsv"), b"").unwrap();
                fs::write(
                    target.join("folder-skips.json"),
                    br#"{ "version":1, "folders":{} }"#,
                )
                .unwrap();
            }
            let snapshot = || {
                PortableProfileFile::ALL.map(|file| fs::read(target.join(file.file_name())).ok())
            };
            let originals = snapshot();
            let settings = target.join("settings.conf");
            for (index, stop) in PortableProfileFile::ALL.iter().enumerate() {
                interrupted_copy(&root, &format!("install:{}", stop.file_name()), 91);
                assert!(crate::profile_restore::pending(&settings).unwrap());
                assert!(Settings::default().save_to(&settings).is_err());
                assert!(detect_startup_import_in(&source, &target).is_none());
                for (i, file) in PortableProfileFile::ALL.iter().enumerate() {
                    if i <= index {
                        assert_eq!(
                            fs::read(target.join(file.file_name())).unwrap(),
                            before[file.file_name()]
                        );
                    }
                }
                if *stop == PortableProfileFile::FolderSkips {
                    interrupted_copy(&root, "undo:annotations.json", 91);
                    assert!(crate::profile_restore::pending(&settings).unwrap());
                }
                interrupted_copy(&root, "restart", 0);
                assert!(!crate::profile_restore::pending(&settings).unwrap());
                assert_eq!(snapshot(), originals);
                assert_eq!(
                    detect_startup_import_in(&source, &target).is_some(),
                    !existing
                );
            }
            assert_eq!(snapshot_dir_files(&source), before);
        }
    }

    #[test]
    fn unresolved_portable_import_blocks_all_media_writers_until_undo() {
        use crate::store::AnnotationEdit;
        let root = TestDir::new("portable-crash");
        let source = root.join("standard");
        let target = root.join("portable_data");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&target).unwrap();
        populate_standard_profile(&source);
        let queue_path = target.join("queue.json");
        let mut queue = QueueStore::load_from(&queue_path);
        let mut store = Store::load_from_dir(&target);
        let annotations = store.annotation_target().unwrap();
        interrupted_copy(&root, "install:folder-skips.json", 91);
        let pending = snapshot_dir_files(&target);
        assert!(store.clear_progress().is_err());
        assert!(store.clear_recent().is_err());
        assert!(queue.sync_from_queue(&PlayQueue::new()).is_ok()); // unchanged
        assert!(queue.save_to(&queue_path, &PlayQueue::new()).is_err());
        let uri = MediaUri::parse("https://example.com/clip.mp4");
        assert!(
            annotations
                .transact(
                    Some((&[uri], &AnnotationEdit::Rating { rating: 1 })),
                    "test",
                    |_, _| Ok(std::sync::Arc::new(())),
                    || Ok(())
                )
                .is_err()
        );
        let folder = target.canonicalize().unwrap();
        assert!(
            store
                .save_folder_skip(
                    &folder,
                    FolderSkip::default(),
                    FolderSkip {
                        intro_seconds: 1,
                        outro_seconds: 0
                    }
                )
                .is_err()
        );
        assert_eq!(snapshot_dir_files(&target), pending);
        interrupted_copy(&root, "restart", 0);
        assert!(is_portable_dir_fresh(&target));
        store
            .save_folder_skip(
                &folder,
                FolderSkip::default(),
                FolderSkip {
                    intro_seconds: 1,
                    outro_seconds: 0,
                },
            )
            .unwrap();
    }

    #[test]
    fn recovery_preserves_external_edits_and_rejects_corrupt_or_misbound_records() {
        let root = TestDir::new("portable-crash");
        let source = root.join("standard");
        let target = root.join("portable_data");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&target).unwrap();
        populate_standard_profile(&source);
        interrupted_copy(&root, "install:queue.json", 91);
        let settings = target.join("settings.conf");
        let journal = crate::profile_restore::portable_journal_path(&settings);
        let original = fs::read(&journal).unwrap();
        let mut corrupt = original.clone();
        corrupt[0] ^= 1;
        fs::write(&journal, &corrupt).unwrap();
        let pending = snapshot_dir_files(&target);
        interrupted_copy(&root, "blocked", 0);
        assert_eq!(snapshot_dir_files(&target), pending);
        let other = root.join("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join(journal.file_name().unwrap()), &original).unwrap();
        let other_settings = other.join("settings.conf");
        fs::copy(&settings, &other_settings).unwrap();
        let lock = crate::profile_restore::lock(&other_settings).unwrap();
        assert!(super::recover_before_load(&other_settings, &lock).is_err());
        assert!(other_settings.exists());
        fs::write(&journal, &original).unwrap();
        let queue = target.join("queue.json");
        fs::write(&queue, b"external edit").unwrap();
        interrupted_copy(&root, "blocked", 0);
        assert_eq!(fs::read(&queue).unwrap(), b"external edit");
        assert_eq!(fs::read(&journal).unwrap(), original);
        fs::copy(source.join("queue.json"), queue).unwrap();
        interrupted_copy(&root, "restart", 0);
        assert!(is_portable_dir_fresh(&target));
    }

    #[test]
    fn fresh_portable_detection_ignores_runtime_logs_locks_and_bundled_plugins() {
        let root = TestDir::new("portable-detect-fresh");
        let standard = root.join("standard");
        let portable = root.join("portable_data");
        fs::create_dir_all(&standard).unwrap();
        fs::create_dir_all(&portable).unwrap();

        // Empty standard dir -> no candidate.
        assert!(is_portable_dir_fresh(&portable));
        assert_eq!(detect_startup_import_in(&standard, &portable), None);

        // Runtime startup artifacts in portable_data must NOT mark it non-fresh.
        fs::create_dir_all(portable.join("logs")).unwrap();
        fs::write(portable.join("logs/iris.log"), b"startup log").unwrap();
        fs::write(portable.join(".iris-instance.lock"), b"").unwrap();
        fs::write(portable.join("startup-health.json"), b"{\"version\":1}").unwrap();
        fs::write(portable.join("records.lock"), b"").unwrap();
        fs::create_dir_all(portable.join("plugins-v2/installed")).unwrap();
        assert!(is_portable_dir_fresh(&portable));

        // Once standard dir has settings.conf, startup candidate is detected!
        Settings::default()
            .save_to(&standard.join("settings.conf"))
            .unwrap();
        let cand = detect_startup_import_in(&standard, &portable).expect("startup candidate");
        assert_eq!(cand.available_files, vec![PortableProfileFile::Settings]);
        assert!(!cand.target_has_existing_data);
    }

    #[test]
    fn portable_import_reconfirms_peer_writes_and_changed_file_list_before_commit() {
        let root = TestDir::new("portable-confirm");
        let source = root.join("standard");
        let target = root.join("portable_data");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(source.join("records.tsv"), b"").unwrap();
        let initial = detect_startup_import_in(&source, &target).unwrap();
        let mut store = Store::load_from_dir(&target);
        let mut peer = Store::load_from_dir(&target);
        let movie = root.join("episode.mp4");
        assert!(peer.remember_path(&movie, 40., 120., false));
        let receipt = peer.prepare_progress_flush().unwrap().run();
        assert!(receipt.is_committed());

        let mut submit = |candidate: &super::PortableImportCandidate| {
            copy_portable_profile_in(candidate, &[], &mut store, |_| {
                panic!("premature retirement")
            })
        };
        let Err(PortableImportError::ConfirmationChanged(overwrite)) = submit(&initial) else {
            panic!("a peer wrote progress after the startup prompt opened");
        };
        assert!(overwrite.target_has_existing_data);
        fs::write(source.join("recent.tsv"), b"").unwrap();
        let Err(PortableImportError::ConfirmationChanged(updated)) = submit(&overwrite) else {
            panic!("new source files were not shown in the prompt");
        };
        assert_eq!(
            updated.available_files,
            [PortableProfileFile::Records, PortableProfileFile::Recent]
        );
        assert!(updated.target_has_existing_data);
        assert!(!target.join(PORTABLE_IMPORT_STATE_FILE).exists());
        assert!(!target.join("recent.tsv").exists());
        assert_eq!(Store::load_from_dir(&target).resume_path(&movie), 40.);

        copy_portable_profile_in(&updated, &[], &mut store, |_| {
            peer.retire_replaced_records()
        })
        .unwrap();
        peer.finish_progress_flush(receipt);
        assert!(Store::load_from_dir(&target).records().is_empty());
    }

    #[test]
    fn unchanged_empty_target_created_after_probe_does_not_require_overwrite() {
        let root = TestDir::new("portable-identical");
        let source = root.join("standard");
        let target = root.join("portable_data");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(source.join("recent.tsv"), b"").unwrap();
        let candidate = detect_startup_import_in(&source, &target).unwrap();
        fs::write(target.join("recent.tsv"), b"").unwrap();
        copy_portable_profile_in(&candidate, &[], &mut Store::default(), |_| {}).unwrap();
    }

    #[test]
    fn non_empty_portable_dir_suppresses_startup_prompt_but_keeps_manual_probe() {
        let root = TestDir::new("portable-non-empty");
        let standard = root.join("standard");
        let portable = root.join("portable_data");
        fs::create_dir_all(&standard).unwrap();
        fs::create_dir_all(&portable).unwrap();

        Settings::default()
            .save_to(&standard.join("settings.conf"))
            .unwrap();
        fs::write(portable.join("keymap.json"), b"{}").unwrap();

        assert!(!is_portable_dir_fresh(&portable));
        assert_eq!(detect_startup_import_in(&standard, &portable), None);

        let manual = probe_portable_import_in(&standard, &portable).expect("manual probe");
        assert!(manual.target_has_existing_data);
        assert_eq!(manual.available_files, vec![PortableProfileFile::Settings]);
    }

    #[test]
    fn decline_persists_decision_and_prevents_reprompt_while_allowing_later_manual_import() {
        let root = TestDir::new("portable-decline");
        let standard = root.join("standard");
        let portable = root.join("portable_data");
        fs::create_dir_all(&standard).unwrap();
        fs::create_dir_all(&portable).unwrap();

        Settings::default()
            .save_to(&standard.join("settings.conf"))
            .unwrap();
        assert!(detect_startup_import_in(&standard, &portable).is_some());

        record_portable_import_decision_in(&portable, PortableImportDecision::Declined).unwrap();
        assert!(portable.join(PORTABLE_IMPORT_STATE_FILE).is_file());
        assert!(!is_portable_dir_fresh(&portable));
        assert_eq!(detect_startup_import_in(&standard, &portable), None);

        // User can still import manually from Settings -> General later!
        let manual = probe_portable_import_in(&standard, &portable).expect("manual probe");
        assert!(!manual.target_has_existing_data);
        copy_portable_profile_in(&manual, &[], &mut Store::default(), |_| {}).unwrap();
        let bytes = fs::read(portable.join(PORTABLE_IMPORT_STATE_FILE)).unwrap();
        let marker: super::PortableImportStateRecord =
            crate::bounded_json::decode(&bytes, super::MAX_STATE_FILE_BYTES).unwrap();
        assert_eq!(marker.status, PortableImportDecision::Imported);
    }

    #[test]
    fn portable_import_rolls_back_when_a_target_was_replaced_with_equal_bytes() {
        use crate::fs_util::{FileStamp, atomic_write};
        use crate::profile_restore;

        let target = TestDir::new("portable-replacement");
        let settings = target.join("settings.conf");
        let _guard = profile_restore::lock(&settings).unwrap();
        let file = PortableProfileFile::Keymap;
        let old = br#"{"scheme":"iina","overrides":{}}"#;
        fs::write(target.join(file.file_name()), old).unwrap();
        let (path, original) =
            super::read_target(&target, file.file_name(), file.max_bytes()).unwrap();
        let plan = [
            super::TargetBackup {
                file: PortableProfileFile::Settings,
                path: settings.clone(),
                original: None,
                payload: b"seek_step = 12\n".to_vec(),
            },
            super::TargetBackup {
                file,
                path: path.clone(),
                original,
                payload: br#"{"scheme":"iina","overrides":{"play_pause":"p"}}"#.to_vec(),
            },
        ];
        atomic_write(&path, old).unwrap();
        let replacement = FileStamp::read(&path).unwrap();
        assert_eq!(
            super::recovery::install(&target, &plan),
            Err(PortableImportError::TargetWriteBlocked(vec![
                file.file_name()
            ]))
        );
        assert_eq!(fs::read(&path).unwrap(), old);
        assert_eq!(FileStamp::read(&path).unwrap(), replacement);
        assert!(!settings.exists() && !profile_restore::pending(&settings).unwrap());
    }

    #[test]
    fn portable_import_preserves_unrecognized_decision_records_even_after_commit() {
        let target = TestDir::new("portable-decision");
        let marker = target.join(PORTABLE_IMPORT_STATE_FILE);
        let oversized = " ".repeat(super::MAX_STATE_FILE_BYTES + 1);
        for original in [
            "{",
            r#"{"version":1,"status":"declined","future":1}"#,
            r#"{"version":1,"version":1,"status":"declined"}"#,
            &oversized,
            r#"{"version":2,"status":"declined"}"#,
        ] {
            fs::write(&marker, original).unwrap();
            assert_eq!(
                record_portable_import_decision_in(&target, PortableImportDecision::Imported),
                Err(PortableImportError::TargetWriteBlocked(vec![
                    PORTABLE_IMPORT_STATE_FILE
                ]))
            );
            assert_eq!(fs::read_to_string(&marker).unwrap(), original);
        }
        let source = TestDir::new("portable-decision-source");
        fs::write(source.join("settings.conf"), "seek_step = 17\n").unwrap();
        let original = fs::read(&marker).unwrap();
        copy_without_peers(&source, &target, &[]).unwrap();
        assert_eq!(
            Settings::load_from(&target.join("settings.conf")).seek_step,
            17.
        );
        assert_eq!(fs::read(&marker).unwrap(), original);
    }

    #[test]
    fn portable_import_cannot_claim_overrides_as_files_or_locks() {
        // The profile and its overrides belong to the process, not to a test thread.
        let Some(root) = std::env::var_os("IRIS_TEST_PORTABLE_OVERRIDES") else {
            let root = TestDir::new("portable-overrides");
            let target = root.join("portable_data");
            let (_, name) = concat!(
                module_path!(),
                "::portable_import_cannot_claim_overrides_as_files_or_locks"
            )
            .split_once("::")
            .unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env("IRIS_TEST_PORTABLE_OVERRIDES", root.path())
                .env("IRIS_SETTINGS", target.join("settings.conf"))
                .env("IRIS_KEYMAP", target.join("keymap.json/keys"))
                .env("IRIS_PRESETS", target.join("records.lock"))
                .status()
                .unwrap();
            assert!(status.success());
            assert!(target.join("settings.conf").is_file());
            return;
        };
        let root = PathBuf::from(root);
        assert_eq!(root.parent(), Some(std::env::temp_dir().as_path()));
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("iris-portable-overrides-")
        );
        let source = root.join("standard");
        let target = root.join("portable_data");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&target).unwrap();
        for (name, bytes) in [
            ("keymap.json", r#"{"scheme":"iina","overrides":{}}"#),
            ("recent.tsv", ""),
        ] {
            fs::write(source.join(name), bytes).unwrap();
            assert!(copy_without_peers(&source, &target, &[]).is_err());
            assert!(!target.join(name).exists() && !target.join("records.lock").exists());
            fs::remove_file(source.join(name)).unwrap();
        }
        fs::write(source.join("settings.conf"), "seek_step = 17\n").unwrap();
        copy_without_peers(&source, &target, &[]).unwrap();
        assert!(!Keymap::load().is_write_blocked());
        assert!(!PresetManager::load().is_write_blocked());
    }

    #[test]
    fn copy_imports_all_eligible_files_skips_transients_and_leaves_source_untouched() {
        let root = TestDir::new("portable-copy-full");
        let standard = root.join("standard");
        let portable = root.join("portable_data");
        fs::create_dir_all(&standard).unwrap();
        fs::create_dir_all(&portable).unwrap();

        populate_standard_profile(&standard);
        // Add transient caches, logs, locks, swap files, credentials, and plugin runtime dirs.
        fs::create_dir_all(standard.join("logs")).unwrap();
        fs::write(standard.join("logs/iris.log"), b"log line").unwrap();
        fs::write(standard.join("iris.log"), b"root log").unwrap();
        fs::write(standard.join("events.jsonl"), b"{}\n").unwrap();
        fs::create_dir_all(standard.join("cache")).unwrap();
        fs::write(standard.join("cache/thumb.bin"), b"cache").unwrap();
        fs::create_dir_all(standard.join("updates")).unwrap();
        fs::write(standard.join("updates/pkg.zip.part"), b"partial").unwrap();
        fs::write(standard.join("settings.conf.tmp"), b"tmp").unwrap();
        fs::write(standard.join("settings.conf.swp"), b"swp").unwrap();
        fs::write(standard.join(".iris-instance.lock"), b"").unwrap();
        fs::write(standard.join("startup-health.json"), b"{\"version\":1}").unwrap();
        fs::write(
            standard.join("credential_index.json"),
            b"{\"plugin-v2.abc\":[\"token\"]}",
        )
        .unwrap();
        fs::create_dir_all(standard.join("plugins-v2/installed")).unwrap();
        fs::write(standard.join("plugins-v2/installed/demo.json"), b"{}").unwrap();
        fs::create_dir_all(standard.join("plugin-v2-state")).unwrap();
        fs::write(standard.join("plugin-v2-state/abc.json"), b"{}").unwrap();

        let source_before = snapshot_dir_files(&standard);
        let report = copy_without_peers(&standard, &portable, &[]).expect("import ok");
        assert_eq!(report.copied_files, PortableProfileFile::ALL.to_vec());
        assert!(report.skipped_symlinks.is_empty());

        // Source directory must be 100% untouched (zero files added, modified, or removed).
        assert_eq!(snapshot_dir_files(&standard), source_before);

        // Eligible files copied faithfully and parse cleanly.
        assert_eq!(
            Settings::load_from(&portable.join("settings.conf")).theme_id,
            "daylight"
        );
        assert_eq!(
            Keymap::load_from(&portable.join("keymap.json")).scheme,
            KeymapScheme::Iina
        );
        assert!(
            PresetManager::load_from(&portable.join("presets.json"))
                .get("desk")
                .is_some()
        );
        assert_eq!(
            LocationStore::load_from(&portable.join("locations.json"))
                .bookmarks
                .len(),
            1
        );
        let reloaded_store = Store::load_from_dir(&portable);
        assert_eq!(reloaded_store.favorites().len(), 1);
        assert_eq!(reloaded_store.recent().len(), 1);
        assert_eq!(
            QueueStore::load_from(&portable.join("queue.json"))
                .items()
                .len(),
            1
        );
        assert!(portable.join("annotations.json").is_file());
        assert!(portable.join("folder-skips.json").is_file());
        assert!(portable.join(PORTABLE_IMPORT_STATE_FILE).is_file());

        // Transients, credentials, logs, caches, locks, and plugin dirs must NEVER be copied.
        for forbidden in [
            "logs",
            "iris.log",
            "events.jsonl",
            "cache",
            "updates",
            "settings.conf.tmp",
            "settings.conf.swp",
            ".iris-instance.lock",
            "startup-health.json",
            "credential_index.json",
            "plugins-v2",
            "plugin-v2-state",
        ] {
            assert!(
                !portable.join(forbidden).exists(),
                "forbidden entry {forbidden} must not be copied"
            );
        }

        // Subsequent startup detection must not prompt again.
        assert_eq!(detect_startup_import_in(&standard, &portable), None);
    }

    #[test]
    fn portable_import_retains_local_telemetry_choices_and_inherits_unset_ones() {
        let root = TestDir::new("portable-telemetry");
        let standard = root.join("standard");
        let portable = root.join("portable_data");
        fs::create_dir(&standard).unwrap();
        fs::create_dir(&portable).unwrap();
        let source = standard.join("settings.conf");
        let target = portable.join("settings.conf");
        let text = "telemetry_enabled = false\ntelemetry_errors = false\n";
        fs::write(&source, text).unwrap();
        copy_without_peers(&standard, &portable, &[]).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), text);

        // The standard profile enables telemetry twice and omits diagnostics.
        // Neither should override the portable profile's existing opt-outs.
        let text = "telemetry_enabled = true\n# keep\r\ntelemetry_enabled=true\r\n\
                    theme_id = daylight\r\nfuture = a=b";
        fs::write(&source, text).unwrap();
        copy_without_peers(&standard, &portable, &[]).unwrap();
        assert_eq!(fs::read_to_string(&source).unwrap(), text);
        let merged = fs::read_to_string(&target).unwrap();
        assert_eq!(
            merged,
            "# keep\r\ntheme_id = daylight\r\nfuture = a=b\n\
             telemetry_enabled = false\ntelemetry_errors = false\n"
        );
        let settings = Settings::load_from(&target);
        assert_eq!(settings.theme_id, "daylight");
        assert!(!settings.telemetry_enabled && !settings.telemetry_errors);

        fs::write(
            &target,
            "telemetry_enabled = false\ntelemetry_enabled = true",
        )
        .unwrap();
        fs::write(&source, "telemetry_enabled=false\ntelemetry_errors=false").unwrap();
        copy_without_peers(&standard, &portable, &[]).unwrap();
        let settings = Settings::load_from(&target);
        assert!(settings.telemetry_enabled && !settings.telemetry_errors);
    }

    #[test]
    fn portable_import_blocks_invalid_telemetry_choices_before_install() {
        let root = TestDir::new("portable-telemetry-invalid");
        let standard = root.join("standard");
        let portable = root.join("portable_data");
        fs::create_dir(&standard).unwrap();
        fs::create_dir(&portable).unwrap();
        let source = standard.join("settings.conf");
        let target = portable.join("settings.conf");
        fs::write(&source, "telemetry_enabled = true").unwrap();
        fs::write(&target, "telemetry_errors = invalid").unwrap();
        assert!(matches!(
            copy_without_peers(&standard, &portable, &[]),
            Err(PortableImportError::TargetWriteBlocked(_))
        ));
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            "telemetry_errors = invalid"
        );

        fs::write(&target, "telemetry_enabled = false").unwrap();
        for text in [
            "telemetry_enabled = invalid".to_owned(),
            "#".repeat(super::MAX_SETTINGS_FILE_BYTES),
        ] {
            fs::write(&source, text).unwrap();
            assert!(matches!(
                copy_without_peers(&standard, &portable, &[]),
                Err(PortableImportError::InvalidSourceFile {
                    file: "settings.conf",
                    ..
                })
            ));
            assert_eq!(
                fs::read_to_string(&target).unwrap(),
                "telemetry_enabled = false"
            );
        }
        assert!(!portable.join(PORTABLE_IMPORT_STATE_FILE).exists());
    }

    #[test]
    fn corrupt_or_unreadable_source_fails_closed_with_zero_writes_to_portable_dir() {
        let root = TestDir::new("portable-fail-closed");
        let standard = root.join("standard");
        let portable = root.join("portable_data");
        fs::create_dir_all(&standard).unwrap();
        fs::create_dir_all(&portable).unwrap();

        // Valid settings.conf paired with corrupt keymap.json must write NOTHING.
        Settings {
            theme_id: "nord".into(),
            ..Settings::default()
        }
        .save_to(&standard.join("settings.conf"))
        .unwrap();
        let _ = fs::remove_file(standard.join(".iris-profile-restore.lock"));
        fs::write(standard.join("keymap.json"), b"{ broken json").unwrap();

        let err = copy_without_peers(&standard, &portable, &[]).unwrap_err();
        assert!(
            matches!(
                err,
                PortableImportError::InvalidSourceFile {
                    file: "keymap.json",
                    ..
                }
            ),
            "unexpected error: {err:?}"
        );
        assert_eq!(fs::read_dir(&portable).unwrap().count(), 0);

        // Corrupt records.tsv fails closed too.
        fs::remove_file(standard.join("keymap.json")).unwrap();
        fs::write(standard.join("records.tsv"), b"not-valid-hex\t1\t0\t0\n").unwrap();
        let err = copy_without_peers(&standard, &portable, &[]).unwrap_err();
        assert!(matches!(
            err,
            PortableImportError::InvalidSourceFile {
                file: "records.tsv",
                ..
            }
        ));
        assert_eq!(fs::read_dir(&portable).unwrap().count(), 0);

        // Directory masquerading as settings.conf fails closed.
        fs::remove_file(standard.join("records.tsv")).unwrap();
        fs::remove_file(standard.join("settings.conf")).unwrap();
        fs::create_dir(standard.join("settings.conf")).unwrap();
        let err = copy_without_peers(&standard, &portable, &[]).unwrap_err();
        assert!(matches!(
            err,
            PortableImportError::UnreadableSource {
                file: "settings.conf",
                ..
            }
        ));
        assert_eq!(fs::read_dir(&portable).unwrap().count(), 0);
    }

    #[test]
    fn rejects_same_dir_traversal_pending_restore_write_blocks_and_unsafe_targets() {
        let root = TestDir::new("portable-guards");
        let standard = root.join("standard");
        let portable = root.join("portable_data");
        fs::create_dir_all(&standard).unwrap();
        fs::create_dir_all(&portable).unwrap();
        Settings::default()
            .save_to(&standard.join("settings.conf"))
            .unwrap();
        let _ = fs::remove_file(standard.join(".iris-profile-restore.lock"));

        // Same directory rejected.
        assert_eq!(
            copy_without_peers(&standard, &standard, &[]),
            Err(PortableImportError::SameDirectory)
        );
        assert_eq!(detect_startup_import_in(&standard, &standard), None);

        // Path traversal rejected.
        let traversed = standard.join("..").join("standard");
        assert_eq!(
            copy_without_peers(&traversed, &portable, &[]),
            Err(PortableImportError::UnsafeDirectory("source"))
        );
        assert_eq!(detect_startup_import_in(&traversed, &portable), None);

        // Pending restore journal in source rejected fail-closed.
        fs::write(standard.join(".iris-profile-restore"), b"pending").unwrap();
        assert_eq!(
            copy_without_peers(&standard, &portable, &[]),
            Err(PortableImportError::PendingProfileRestore("source"))
        );
        assert_eq!(detect_startup_import_in(&standard, &portable), None);
        fs::remove_file(standard.join(".iris-profile-restore")).unwrap();

        // Write-blocked target refuses before writing anything.
        assert_eq!(
            copy_without_peers(&standard, &portable, &["settings.conf"]),
            Err(PortableImportError::TargetWriteBlocked(vec![
                "settings.conf"
            ]))
        );
        assert!(!portable.join("settings.conf").exists());

        // Corrupt existing target file fails closed even when caller didn't pre-flag it.
        fs::write(portable.join("settings.conf"), "corrupt line no equals").unwrap();
        assert_eq!(
            copy_without_peers(&standard, &portable, &[]),
            Err(PortableImportError::TargetWriteBlocked(vec![
                "settings.conf"
            ]))
        );
        assert_eq!(
            fs::read_to_string(portable.join("settings.conf")).unwrap(),
            "corrupt line no equals"
        );
        fs::remove_file(portable.join("settings.conf")).unwrap();

        // Directory at target settings.conf refuses as UnsafeTargetEntry.
        fs::create_dir(portable.join("settings.conf")).unwrap();
        assert_eq!(
            copy_without_peers(&standard, &portable, &[]),
            Err(PortableImportError::UnsafeTargetEntry("settings.conf"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn skips_symlinked_source_files_and_rejects_symlinked_dirs_on_unix() {
        let root = TestDir::new("portable-symlinks-unix");
        let standard = root.join("standard");
        let portable = root.join("portable_data");
        let outside = root.join("outside_secret.txt");
        fs::create_dir_all(&standard).unwrap();
        fs::create_dir_all(&portable).unwrap();
        fs::write(&outside, b"TOP SECRET").unwrap();

        Settings {
            theme_id: "oled".into(),
            ..Settings::default()
        }
        .save_to(&standard.join("settings.conf"))
        .unwrap();
        std::os::unix::fs::symlink(&outside, standard.join("keymap.json")).unwrap();
        std::os::unix::fs::symlink(&outside, standard.join("arbitrary_link")).unwrap();

        let cand = detect_startup_import_in(&standard, &portable).expect("valid settings detected");
        assert_eq!(cand.available_files, vec![PortableProfileFile::Settings]);

        let report = copy_without_peers(&standard, &portable, &[]).unwrap();
        assert_eq!(report.copied_files, vec![PortableProfileFile::Settings]);
        assert_eq!(report.skipped_symlinks, vec![PortableProfileFile::Keymap]);
        assert!(!portable.join("keymap.json").exists());
        assert!(!portable.join("arbitrary_link").exists());

        // Symlinked root directory is rejected.
        let link_source = root.join("link_source");
        std::os::unix::fs::symlink(&standard, &link_source).unwrap();
        assert_eq!(
            copy_without_peers(&link_source, &portable, &[]),
            Err(PortableImportError::UnsafeDirectory("source"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn rejects_windows_junction_reparse_point_directories_and_entries() {
        let root = TestDir::new("portable-junction-win");
        let standard = root.join("standard");
        let portable = root.join("portable_data");
        let outside = root.join("outside_secret");
        let junction = root.join("standard_junction");
        fs::create_dir_all(&standard).unwrap();
        fs::create_dir_all(&portable).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"TOP SECRET").unwrap();
        Settings {
            theme_id: "oled".into(),
            ..Settings::default()
        }
        .save_to(&standard.join("settings.conf"))
        .unwrap();
        let _ = fs::remove_file(standard.join(".iris-profile-restore.lock"));

        let mk_junction = |link: &Path, target: &Path| {
            let status = std::process::Command::new("cmd")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    &link.to_string_lossy(),
                    &target.to_string_lossy(),
                ])
                .status()
                .expect("spawn mklink /J");
            assert!(status.success(), "mklink /J failed for {link:?}");
        };

        // 1. Root directory as an NTFS junction is rejected fail-closed.
        mk_junction(&junction, &standard);
        assert_eq!(detect_startup_import_in(&junction, &portable), None);
        assert_eq!(
            copy_without_peers(&junction, &portable, &[]),
            Err(PortableImportError::UnsafeDirectory("source"))
        );
        assert_eq!(
            copy_without_peers(&standard, &junction, &[]),
            Err(PortableImportError::UnsafeDirectory("target"))
        );
        let _ = fs::remove_dir(&junction);

        // 2. NTFS junction placed at an eligible source entry (`keymap.json`) is skipped
        //    without following while valid `settings.conf` still copies cleanly.
        let src_entry_junction = standard.join("keymap.json");
        mk_junction(&src_entry_junction, &outside);
        let cand = detect_startup_import_in(&standard, &portable).expect("candidate");
        assert_eq!(cand.available_files, vec![PortableProfileFile::Settings]);
        let report = copy_without_peers(&standard, &portable, &[]).unwrap();
        assert_eq!(report.copied_files, vec![PortableProfileFile::Settings]);
        assert_eq!(report.skipped_symlinks, vec![PortableProfileFile::Keymap]);
        assert!(!portable.join("keymap.json").exists());
        let _ = fs::remove_dir(&src_entry_junction);

        // 3. NTFS junction placed at a target entry (`settings.conf`) fails closed.
        let portable2 = root.join("portable_data_2");
        fs::create_dir_all(&portable2).unwrap();
        let dst_entry_junction = portable2.join("settings.conf");
        mk_junction(&dst_entry_junction, &outside);
        assert_eq!(
            copy_without_peers(&standard, &portable2, &[]),
            Err(PortableImportError::UnsafeTargetEntry("settings.conf"))
        );
        let _ = fs::remove_dir(&dst_entry_junction);
    }
}
