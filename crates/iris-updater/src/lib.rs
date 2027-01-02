//! Client release update discovery, streaming SHA-256 verification, background
//! archive staging, and in-place self-replacement across macOS and Windows.
//!
//! No GPUI or native windowing dependencies live here; `iris-app` drives
//! [`UpdaterHandle`] and translates [`UpdaterEvent`]s into pure domain changes.

mod apply;
mod delta;
mod manifest;
pub mod recovery;
mod signature;
mod windows_swap;

use std::fs::OpenOptions;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use iris_base::rt::{CancelToken, CheckedIdCounter, ThreadRole, spawn_thread};
use serde::{Deserialize, Serialize};

#[cfg(target_os = "windows")]
pub use apply::spawn_windows_swap_helper_with_pid;
pub use apply::{
    InstallTargetKind, RelaunchError, cleanup_stale_updates, inspect_current_install_target,
    spawn_in_place_relaunch, windows_swap_command,
};
pub use delta::{
    DELTA_MANIFEST_SCHEMA, DeltaEntry, DeltaManifestDoc, apply_binary_patch,
    compute_canonical_tree_sha256,
};
pub use iris_base::semver::{SemVer, parse_semver};
pub use manifest::{
    DEFAULT_GITHUB_API_LATEST_URL, DEFAULT_LATEST_JSON_URL, PlatformTarget,
    current_platform_target, select_asset_for_target, select_delta_for_target,
};
pub use signature::{
    MANIFEST_SIGNATURE_CONTEXT, embedded_manifest_keys, parse_public_keys,
    verify_manifest_signature,
};
pub use windows_swap::{WINDOWS_SWAP_APPLY_ARG, WINDOWS_SWAP_HELPER_EXE, run_windows_swap_helper};

/// Opens an existing regular file without following a final symlink or reparse
/// point. Update archives and staged payloads are untrusted filesystem inputs,
/// so metadata checks alone are insufficient against a replace-after-check race.
pub(crate) fn open_regular_nofollow(path: &Path) -> io::Result<std::fs::File> {
    iris_base::fs_util::open_regular_file(path)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "file not found"))
}

fn open_write_regular_nofollow(path: &Path, create_new: bool) -> io::Result<std::fs::File> {
    let mut options = OpenOptions::new();
    options.write(true);
    if create_new {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() || iris_base::fs_util::is_symlink_or_reparse(&meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a regular file",
        ));
    }
    Ok(file)
}

/// Creates a new regular file and refuses an existing destination. `create`
/// would follow a symlink planted between preflight and extraction.
pub(crate) fn create_new_regular_file(path: &Path) -> io::Result<std::fs::File> {
    open_write_regular_nofollow(path, true)
}

/// Opens a regular file for truncating writes without following a final
/// symlink or reparse point. Used for the helper log, which is intentionally
/// replaced on each handoff.
pub(crate) fn create_truncated_regular_file(path: &Path) -> io::Result<std::fs::File> {
    open_write_regular_nofollow(path, false)
}

/// Returns `true` when `name` refers to a protected Inno Setup uninstaller file that must
/// never be overwritten or removed during delta updates (`[CORE-24]`).
pub(crate) fn is_protected_inno_uninstaller_name(name: &str) -> bool {
    let trimmed = name.trim_end_matches(['.', ' ']);
    [
        "unins000.exe",
        "unins000.dat",
        "unins001.exe",
        "unins001.dat",
    ]
    .iter()
    .any(|u| trimmed.eq_ignore_ascii_case(u))
}

/// Returns `true` when a normalized POSIX relative path targets a protected Inno Setup
/// uninstaller file or the user's `portable_data/` profile directory.
pub(crate) fn is_protected_update_rel_path(rel_posix: &str) -> bool {
    is_protected_inno_uninstaller_name(rel_posix)
        || rel_posix
            .split('/')
            .next()
            .is_some_and(|top| top.eq_ignore_ascii_case(iris_base::fs_util::PORTABLE_DATA_DIR_NAME))
}

/// Kind of platform distribution archive selected for update staging.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetAssetKind {
    MacAppZip,
    WindowsSetupExe,
    WindowsPortableZip,
    WindowsDirDelta,
}

/// Target payload tree kind reconstructed by a signed incremental (`.delta.zip`) update.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeltaTargetKind {
    MacAppZip,
    WindowsDir,
}

/// Verified remote incremental update patch metadata from signed `latest.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseDeltaSpec {
    pub from_version: String,
    pub platform: String,
    pub target_kind: DeltaTargetKind,
    #[serde(default)]
    pub inno_compatible: bool,
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    #[serde(default)]
    pub full_size: Option<u64>,
    pub target_tree_sha256: String,
}

/// Verified remote distribution asset metadata for the current host target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseAssetSpec {
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub size: Option<u64>,
    pub kind: TargetAssetKind,
}

/// Discovered upstream stable release newer than `current_version`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseUpdateInfo {
    pub version: String,
    pub tag: String,
    pub html_url: String,
    pub notes: String,
    pub published_at: Option<String>,
    pub asset: Option<ReleaseAssetSpec>,
    #[serde(default)]
    pub delta: Option<ReleaseDeltaSpec>,
}

/// Downloaded, SHA-256-verified, and pre-extracted update payload ready to swap on restart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedUpdate {
    pub version: String,
    pub kind: TargetAssetKind,
    pub staging_dir: PathBuf,
    /// Extracted `Iris.app` (macOS), extracted `Iris` dir (Windows portable/delta), or verified `*-setup.exe`.
    pub payload_path: PathBuf,
    /// Expected SHA-256 hex digest of the staged payload (installer file SHA-256 for
    /// `WindowsSetupExe`, canonical tree SHA-256 for extracted Windows directory payloads
    /// and macOS `.app` bundles).
    pub payload_sha256: String,
    /// True when this payload was reconstructed from a signed incremental `.delta.zip`.
    pub used_delta: bool,
    /// Validated relative POSIX paths to remove during Windows in-place directory delta swaps.
    pub deleted_rel_paths: Vec<String>,
    /// Verified macOS code-signing requirement enforced during handoff and replacement
    /// (the installed bundle's certificate-backed designated requirement when present,
    /// or the canonical Iris bundle identifier requirement otherwise). `None` for non-macOS payloads.
    pub macos_signing_requirement: Option<String>,
}

/// Structured reason explaining why in-place update replacement is unavailable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FallbackReason {
    CannotLocateExecutable,
    NotMacAppBundle,
    MacReadOnlyDiskImage,
    MacAppTranslocation,
    CannotResolveInstallDir,
    InstallDirNotWritable,
    UnsupportedPlatform,
    UnsignedRelease,
    NoPlatformAsset,
    Custom(String),
}

impl std::fmt::Display for FallbackReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::CannotLocateExecutable => "cannot locate current executable path",
            Self::NotMacAppBundle => {
                "not launched from a standard .app bundle; download manually to update"
            }
            Self::MacReadOnlyDiskImage => {
                "running from a read-only disk image (.dmg); drag Iris to Applications first"
            }
            Self::MacAppTranslocation => {
                "running under macOS App Translocation; move Iris to Applications first"
            }
            Self::CannotResolveInstallDir => "cannot resolve installation directory",
            Self::InstallDirNotWritable => {
                "installation directory is not writable for automatic replacement"
            }
            Self::UnsupportedPlatform => {
                "in-place executable replacement is not supported on this platform"
            }
            Self::UnsignedRelease => {
                "this release has no signed auto-update package; download from the release page"
            }
            Self::NoPlatformAsset => {
                "no auto-update package is available for this platform; download from the release page"
            }
            Self::Custom(text) => text,
        })
    }
}

/// Structured category for [`UpdaterState::Error`] so callers can localize without string matching.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdaterErrorKind {
    SpawnCheckThread,
    SpawnDownloadThread,
    InvalidCurrentVersion,
    CheckFailed,
    CacheDirUnavailable,
    DownloadHttpStatus(u16),
    ArchiveTooLarge,
    DownloadCancelled,
    DownloadTimeout,
    SizeMismatch,
    Sha256Mismatch,
    InvalidArchive,
    CodeSignatureInvalid,
    DownloadOrVerifyFailed,
}

/// Whether the running installation supports automatic in-place replacement or
/// requires manual download for a structured [`FallbackReason`].
///
/// Encoding this as a closed enum makes contradictory states (e.g. in-place
/// enabled alongside a fallback reason) unrepresentable by construction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReplacementCapability {
    InPlace,
    Manual(FallbackReason),
}

impl ReplacementCapability {
    pub const fn can_replace_in_place(&self) -> bool {
        matches!(self, Self::InPlace)
    }

    pub const fn fallback_reason(&self) -> Option<&FallbackReason> {
        if let Self::Manual(reason) = self {
            Some(reason)
        } else {
            None
        }
    }

    fn require_manual(self, reason: FallbackReason) -> Self {
        if matches!(self, Self::InPlace) {
            Self::Manual(reason)
        } else {
            self
        }
    }
}

/// Pure domain state of the client updater surfaced to `iris-app` and `iris`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UpdaterState {
    #[default]
    Idle,
    Checking {
        manual: bool,
    },
    UpToDate {
        current_version: String,
        manual: bool,
    },
    Available {
        info: ReleaseUpdateInfo,
        replacement: ReplacementCapability,
    },
    Downloading {
        info: ReleaseUpdateInfo,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
        is_delta: bool,
    },
    ReadyToRestart {
        info: ReleaseUpdateInfo,
        staged: StagedUpdate,
        replacement: ReplacementCapability,
    },
    Error {
        kind: UpdaterErrorKind,
        message: String,
        retry_info: Option<ReleaseUpdateInfo>,
        manual: bool,
    },
}

impl UpdaterState {
    /// The controller can display the accepted download before its first worker event arrives.
    pub fn downloading(info: ReleaseUpdateInfo) -> Self {
        let is_delta = info.delta.is_some();
        let total_bytes = info
            .delta
            .as_ref()
            .map(|d| d.size)
            .or_else(|| info.asset.as_ref().and_then(|a| a.size));
        Self::Downloading {
            info,
            downloaded_bytes: 0,
            total_bytes,
            is_delta,
        }
    }
}

/// Asynchronous event emitted by the `iris-updater` background worker thread.
#[derive(Clone, Debug)]
pub enum UpdaterEvent {
    StateChanged { job_id: u64, state: UpdaterState },
}

/// Endpoint and directory configuration for [`UpdaterHandle`].
#[derive(Clone, Debug)]
pub struct UpdaterConfig {
    pub current_version: String,
    pub latest_json_url: String,
    pub github_api_latest_url: String,
    pub updates_root: Option<PathBuf>,
    pub install_target: InstallTargetKind,
    pub platform_target: Option<PlatformTarget>,
    pub allow_loopback_http: bool,
    /// Ed25519 keys trusted to sign `latest.json`; empty disables auto-install.
    pub manifest_keys: Vec<[u8; 32]>,
}

impl UpdaterConfig {
    pub fn production() -> Self {
        let updates_root = iris_base::fs_util::data_dir().map(|d| d.join("updates"));
        let current_version = env!("CARGO_PKG_VERSION").to_owned();
        if let Some(ref root) = updates_root {
            cleanup_stale_updates(root, &current_version);
        }
        Self {
            current_version,
            latest_json_url: DEFAULT_LATEST_JSON_URL.to_owned(),
            github_api_latest_url: DEFAULT_GITHUB_API_LATEST_URL.to_owned(),
            updates_root,
            install_target: inspect_current_install_target(),
            platform_target: current_platform_target(),
            allow_loopback_http: false,
            manifest_keys: embedded_manifest_keys(),
        }
    }
}

struct ActiveJob {
    id: u64,
    cancel: CancelToken,
    // Taken once by the singleton worker. A cancelled job can be replaced
    // while its worker is still finishing a non-interruptible staging step.
    run: Option<Box<dyn FnOnce(JobEmitter) -> UpdaterState + Send>>,
}

/// Releases the `active` slot for `job_id` on normal completion or unwind so a
/// panicking worker can never deadlock future updater requests.
struct ActiveJobGuard {
    job_id: u64,
    active: Arc<Mutex<Option<ActiveJob>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ActiveJobGuard {
    fn release_if_current(&self) -> bool {
        let mut guard = lock(&self.active);
        let still_active = guard.as_ref().is_some_and(|job| job.id == self.job_id);
        if still_active {
            guard.take();
        }
        still_active
    }
}

impl Drop for ActiveJobGuard {
    fn drop(&mut self) {
        self.release_if_current();
    }
}

/// Thread-safe handle managing at most one active `ThreadRole::AppUpdater` background job.
pub struct UpdaterHandle {
    config: UpdaterConfig,
    tx: UnboundedSender<UpdaterEvent>,
    active: Arc<Mutex<Option<ActiveJob>>>,
    /// Serializes worker spawn/join lifecycle; always acquired before `active` and
    /// never touched by the worker thread itself.
    worker: Mutex<Option<JoinHandle<()>>>,
    next_job_id: CheckedIdCounter,
}

impl UpdaterHandle {
    pub fn new(config: UpdaterConfig) -> (Self, UnboundedReceiver<UpdaterEvent>) {
        let (tx, rx) = unbounded();
        (
            Self {
                config,
                tx,
                active: Arc::new(Mutex::new(None)),
                worker: Mutex::new(None),
                next_job_id: CheckedIdCounter::new(1),
            },
            rx,
        )
    }

    pub fn config(&self) -> &UpdaterConfig {
        &self.config
    }

    /// A cancelled worker can still be finishing I/O, but its slot accepts a successor.
    pub fn is_busy(&self) -> bool {
        lock(&self.active)
            .as_ref()
            .is_some_and(|job| !job.cancel.is_cancelled())
    }

    fn start_job<F>(
        &self,
        initial_state: UpdaterState,
        spawn_err_kind: UpdaterErrorKind,
        spawn_err_retry: Option<ReleaseUpdateInfo>,
        manual: bool,
        run: F,
    ) -> Option<u64>
    where
        F: FnOnce(UpdaterConfig, CancelToken, JobEmitter) -> UpdaterState + Send + 'static,
    {
        self.start_job_with_spawner(
            initial_state,
            spawn_err_kind,
            spawn_err_retry,
            manual,
            run,
            |task| spawn_thread(ThreadRole::AppUpdater, task).map(Some),
        )
    }

    fn start_job_with_spawner<F, S>(
        &self,
        initial_state: UpdaterState,
        spawn_err_kind: UpdaterErrorKind,
        spawn_err_retry: Option<ReleaseUpdateInfo>,
        manual: bool,
        run: F,
        spawner: S,
    ) -> Option<u64>
    where
        F: FnOnce(UpdaterConfig, CancelToken, JobEmitter) -> UpdaterState + Send + 'static,
        S: FnOnce(Box<dyn FnOnce() + Send + 'static>) -> io::Result<Option<JoinHandle<()>>>,
    {
        let mut worker_slot = lock(&self.worker);
        let config = self.config.clone();
        let panic_retry = spawn_err_retry.clone();
        let job_id;
        {
            let mut slot = lock(&self.active);
            if slot.as_ref().is_some_and(|job| !job.cancel.is_cancelled()) {
                return None;
            }
            job_id = self.next_job_id.next()?;
            let job = ActiveJob {
                id: job_id,
                cancel: CancelToken::new(),
                run: Some(Box::new(move |emitter| {
                    emitter.emit(initial_state);
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run(config, emitter.cancel.clone(), emitter)
                    }));
                    result.unwrap_or_else(|_| UpdaterState::Error {
                        kind: if panic_retry.is_some() {
                            UpdaterErrorKind::DownloadOrVerifyFailed
                        } else {
                            UpdaterErrorKind::CheckFailed
                        },
                        message: "update worker panicked".into(),
                        retry_info: panic_retry,
                        manual,
                    })
                })),
            };
            // Replacing a cancelled request and releasing the worker's slot
            // use the same lock. Either this worker takes the new job, or the
            // previous job has already finished and we can spawn a fresh one.
            if slot.replace(job).is_some() {
                return Some(job_id);
            }
        }

        // Only a completed worker can be here. Reap its ThreadLease before
        // acquiring the singleton AppUpdater slot.
        if let Some(prev) = worker_slot.take() {
            let _ = prev.join();
        }
        let tx = self.tx.clone();
        let active = self.active.clone();
        match spawner(Box::new(move || Self::run_jobs(active, tx))) {
            Ok(handle) => {
                *worker_slot = handle;
                Some(job_id)
            }
            Err(err) => {
                {
                    let mut guard = lock(&self.active);
                    if guard.as_ref().is_some_and(|job| job.id == job_id) {
                        guard.take();
                    }
                }
                if err.kind() != io::ErrorKind::WouldBlock {
                    let _ = self.tx.unbounded_send(UpdaterEvent::StateChanged {
                        job_id,
                        state: UpdaterState::Error {
                            kind: spawn_err_kind,
                            message: err.to_string(),
                            retry_info: spawn_err_retry,
                            manual,
                        },
                    });
                    return Some(job_id);
                }
                None
            }
        }
    }

    fn run_jobs(active: Arc<Mutex<Option<ActiveJob>>>, tx: UnboundedSender<UpdaterEvent>) {
        loop {
            let (job_id, cancel, run) = {
                let mut slot = lock(&active);
                let Some(job) = slot.as_mut() else {
                    return; // application shutdown
                };
                (
                    job.id,
                    job.cancel.clone(),
                    job.run.take().expect("one worker per updater"),
                )
            };
            let guard = ActiveJobGuard {
                job_id,
                active: active.clone(),
            };
            let outcome = (!cancel.is_cancelled()).then(|| {
                run(JobEmitter {
                    job_id,
                    active: active.clone(),
                    cancel: cancel.clone(),
                    tx: tx.clone(),
                })
            });
            if guard.release_if_current() {
                if let Some(state) = outcome
                    && !cancel.is_cancelled()
                {
                    let _ = tx.unbounded_send(UpdaterEvent::StateChanged { job_id, state });
                }
                return;
            }
            // The cancelled result has no recipient. Pick up its successor
            // only after all staging work for this job has stopped.
        }
    }

    /// Checks for a release. The controller decides whether to download after discovery.
    /// Returns the monotonic `job_id` assigned to events for this request, or `None` if an
    /// update check or download is already in flight (or the singleton worker slot returned
    /// `WouldBlock`, in which case no event is emitted).
    pub fn start_check(&self, manual: bool) -> Option<u64> {
        self.start_job(
            UpdaterState::Checking { manual },
            UpdaterErrorKind::SpawnCheckThread,
            None,
            manual,
            move |config, cancel, _| run_check(&config, manual, &cancel),
        )
    }

    /// Starts downloading & staging an already-discovered [`ReleaseUpdateInfo`].
    /// Returns the monotonic `job_id` assigned to events for this request, or `None` if another
    /// update job is already active (or the singleton worker slot returned `WouldBlock`).
    pub fn start_download(&self, info: ReleaseUpdateInfo, manual: bool) -> Option<u64> {
        let initial = UpdaterState::downloading(info.clone());
        let retry_info = Some(info.clone());
        self.start_job(
            initial,
            UpdaterErrorKind::SpawnDownloadThread,
            retry_info,
            manual,
            move |config, cancel, emitter| {
                run_download_job(&config, info, manual, &cancel, &emitter)
            },
        )
    }

    /// Revoke a policy job without waiting for the worker. The next accepted
    /// request may reuse the same thread, even before cancellation completes.
    pub fn cancel(&self) {
        if let Some(token) = lock(&self.active).as_ref().map(|job| job.cancel.clone()) {
            token.cancel();
        }
    }

    /// Cancels any active check/download worker and joins it so the singleton
    /// `ThreadRole::AppUpdater` slot is free before returning.
    pub fn shutdown(&self) {
        let mut worker_slot = lock(&self.worker);
        if let Some(job) = lock(&self.active).take() {
            job.cancel.cancel();
        }
        if let Some(handle) = worker_slot.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Clone)]
struct JobEmitter {
    job_id: u64,
    active: Arc<Mutex<Option<ActiveJob>>>,
    cancel: CancelToken,
    tx: UnboundedSender<UpdaterEvent>,
}

impl JobEmitter {
    fn emit(&self, state: UpdaterState) {
        if self.cancel.is_cancelled() {
            return;
        }
        let guard = lock(&self.active);
        if !self.cancel.is_cancelled() && guard.as_ref().is_some_and(|job| job.id == self.job_id) {
            let _ = self.tx.unbounded_send(UpdaterEvent::StateChanged {
                job_id: self.job_id,
                state,
            });
        }
    }
}

impl Drop for UpdaterHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_check(config: &UpdaterConfig, manual: bool, cancel: &CancelToken) -> UpdaterState {
    let Some(current_ver) = parse_semver(&config.current_version) else {
        return UpdaterState::Error {
            kind: UpdaterErrorKind::InvalidCurrentVersion,
            message: config.current_version.clone(),
            retry_info: None,
            manual,
        };
    };
    let Some(discovered) = (match manifest::fetch_latest_release(config, cancel) {
        Ok(rel) => Some(rel),
        Err(err) => {
            log::debug!("update check failed: {err:#}");
            return UpdaterState::Error {
                kind: UpdaterErrorKind::CheckFailed,
                message: err.to_string(),
                retry_info: None,
                manual,
            };
        }
    })
    .filter(|rel| parse_semver(&rel.version).is_some_and(|v| v > current_ver)) else {
        return UpdaterState::UpToDate {
            current_version: config.current_version.clone(),
            manual,
        };
    };
    let mut replacement = config.install_target.replacement_capability();
    if discovered.asset.is_none() {
        replacement = replacement.require_manual(FallbackReason::UnsignedRelease);
    }
    UpdaterState::Available {
        info: discovered,
        replacement,
    }
}

fn make_progress_callback<'a>(
    info: &ReleaseUpdateInfo,
    is_delta: bool,
    cancel: &'a CancelToken,
    emitter: &'a JobEmitter,
) -> impl FnMut(u64, Option<u64>) + 'a {
    let mut last_emit = Instant::now();
    let progress_info = info.clone();
    let progress_emitter = emitter.clone();
    move |downloaded: u64, total: Option<u64>| {
        if cancel.is_cancelled() {
            return;
        }
        let now = Instant::now();
        if now.duration_since(last_emit) >= Duration::from_millis(120)
            || total.is_some_and(|t| downloaded >= t)
        {
            last_emit = now;
            progress_emitter.emit(UpdaterState::Downloading {
                info: progress_info.clone(),
                downloaded_bytes: downloaded,
                total_bytes: total,
                is_delta,
            });
        }
    }
}

fn run_download_job(
    config: &UpdaterConfig,
    info: ReleaseUpdateInfo,
    manual: bool,
    cancel: &CancelToken,
    emitter: &JobEmitter,
) -> UpdaterState {
    let Some(ref asset) = info.asset else {
        let replacement = config
            .install_target
            .replacement_capability()
            .require_manual(FallbackReason::NoPlatformAsset);
        return UpdaterState::Available { info, replacement };
    };
    let Some(ref updates_root) = config.updates_root else {
        return UpdaterState::Error {
            kind: UpdaterErrorKind::CacheDirUnavailable,
            message: "failed to resolve local update cache directory".into(),
            retry_info: Some(info),
            manual,
        };
    };

    if let Some(ref delta) = info.delta {
        let mut on_delta_progress = make_progress_callback(&info, true, cancel, emitter);
        match apply::download_and_stage_delta_update(
            &apply::DeltaStageRequest {
                updates_root,
                install_target: &config.install_target,
                current_version: &config.current_version,
                info: &info,
                delta,
                allow_loopback_http: config.allow_loopback_http,
            },
            cancel,
            &mut on_delta_progress,
        ) {
            Ok(staged) => {
                return UpdaterState::ReadyToRestart {
                    info,
                    staged,
                    replacement: config.install_target.replacement_capability(),
                };
            }
            Err(err) => {
                let kind = apply::classify_download_error(&err);
                if cancel.is_cancelled() || kind == UpdaterErrorKind::DownloadCancelled {
                    return UpdaterState::Error {
                        kind: UpdaterErrorKind::DownloadCancelled,
                        message: err.to_string(),
                        retry_info: Some(info),
                        manual,
                    };
                }
                log::warn!(
                    "incremental update v{} -> v{} failed; falling back to full package: {err:#}",
                    config.current_version,
                    info.version
                );
                emitter.emit(UpdaterState::Downloading {
                    info: info.clone(),
                    downloaded_bytes: 0,
                    total_bytes: asset.size,
                    is_delta: false,
                });
            }
        }
    }

    let mut on_progress = make_progress_callback(&info, false, cancel, emitter);

    match apply::download_and_stage_update(
        updates_root,
        &config.install_target,
        &info,
        asset,
        config.allow_loopback_http,
        cancel,
        &mut on_progress,
    ) {
        Ok(staged) => UpdaterState::ReadyToRestart {
            info,
            staged,
            replacement: config.install_target.replacement_capability(),
        },
        Err(err) => {
            log::warn!("staging client update v{} failed: {err:#}", info.version);
            let kind = apply::classify_download_error(&err);
            UpdaterState::Error {
                kind,
                message: err.to_string(),
                retry_info: Some(info),
                manual,
            }
        }
    }
}

pub(crate) const MAX_EXTRACTED_BYTES: u64 = 512 * 1024 * 1024;
pub(crate) const MAX_ZIP_ENTRIES: usize = 4096;
pub(crate) const MAX_SYMLINK_TARGET_BYTES: u64 = 4096;

#[derive(Debug)]
pub(crate) enum StageError {
    HttpStatus(u16),
    ArchiveTooLarge,
    Cancelled,
    Timeout,
    SizeMismatch { expected: u64, actual: u64 },
    Sha256Mismatch { expected: String, actual: String },
    InvalidArchive(String),
    CodeSignatureInvalid,
}

impl std::fmt::Display for StageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HttpStatus(code) => write!(f, "download returned HTTP {code}"),
            Self::ArchiveTooLarge => f.write_str("update archive exceeds 256 MiB safety limit"),
            Self::Cancelled => f.write_str("download cancelled"),
            Self::Timeout => f.write_str("update download timed out"),
            Self::SizeMismatch { expected, actual } => write!(
                f,
                "update archive size mismatch (expected {expected} B, got {actual} B)"
            ),
            Self::Sha256Mismatch { expected, actual } => write!(
                f,
                "update archive SHA-256 mismatch (expected {expected}, got {actual})"
            ),
            Self::InvalidArchive(detail) => f.write_str(detail),
            Self::CodeSignatureInvalid => {
                f.write_str("updated Iris.app code signature verification failed")
            }
        }
    }
}

impl std::error::Error for StageError {}

fn invalid_archive(reason: impl Into<String>) -> anyhow::Error {
    StageError::InvalidArchive(reason.into()).into()
}

static PROBE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub(crate) fn current_probe_seq() -> u64 {
    PROBE_SEQ.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn probe_dir_writable(dir: &Path) -> bool {
    let pid = std::process::id();
    for _ in 0..8 {
        let seq = PROBE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let probe = dir.join(format!(".iris-upd-probe-{pid}-{seq}"));
        match OpenOptions::new().write(true).create_new(true).open(&probe) {
            Ok(file) => {
                drop(file);
                let _ = std::fs::remove_file(&probe);
                return true;
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => return false,
        }
    }
    false
}

#[inline]
pub(crate) fn is_windows_device_stem(stem: &str) -> bool {
    let stem = stem.trim_end_matches(' ');
    if !matches!(stem.len(), 3..=7) {
        return false;
    }
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
        .iter()
        .any(|dev| stem.eq_ignore_ascii_case(dev))
    {
        return true;
    }
    stem.split_at_checked(3).is_some_and(|(port, n)| {
        (port.eq_ignore_ascii_case("COM") || port.eq_ignore_ascii_case("LPT"))
            && matches!(
                n,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
    })
}

pub(crate) fn is_safe_path_segment(seg: &str) -> bool {
    let invalid_chars = if seg.is_ascii() {
        seg.bytes()
            .any(|b| b < 0x20 || matches!(b, 0x7F | b'/' | b'\\' | b':'))
    } else {
        seg.contains(['/', '\\', ':']) || iris_base::text::has_control_or_bidi(seg)
    };
    !seg.is_empty()
        && !matches!(seg, "." | "..")
        && !seg.ends_with([' ', '.'])
        && !invalid_chars
        && !is_windows_device_stem(seg.split('.').next().unwrap_or(""))
}

pub(crate) fn is_safe_single_filename(name: &str) -> bool {
    name.len() <= 160 && !name.contains("..") && is_safe_path_segment(name)
}

fn reject_unsafe_raw_rel(raw: &str, label: &str) -> anyhow::Result<()> {
    (!raw.is_empty()
        && !raw.contains(['\\', '\0'])
        && !raw.starts_with('/')
        && !iris_base::text::has_control_or_bidi(raw))
    .then_some(())
    .ok_or_else(|| invalid_archive(format!("unsafe {label}: {raw}")))
}

pub(crate) fn validate_relative_zip_path(raw: &str) -> anyhow::Result<PathBuf> {
    reject_unsafe_raw_rel(raw, "ZIP entry path")?;
    let mut clean = PathBuf::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::Normal(seg) => {
                let Some(s) = seg.to_str().filter(|s| is_safe_path_segment(s)) else {
                    return Err(invalid_archive(format!("unsafe ZIP path segment: {raw}")));
                };
                clean.push(s);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(invalid_archive(format!(
                    "out-of-bounds ZIP entry path: {raw}"
                )));
            }
        }
    }
    (!clean.as_os_str().is_empty())
        .then_some(clean)
        .ok_or_else(|| invalid_archive(format!("empty ZIP entry path: {raw}")))
}

pub(crate) fn validate_relative_symlink_target(
    entry_rel: &Path,
    raw_target: &str,
) -> anyhow::Result<PathBuf> {
    if raw_target.len() as u64 > MAX_SYMLINK_TARGET_BYTES {
        return Err(invalid_archive(
            "ZIP symlink target exceeds 4096 byte limit",
        ));
    }
    reject_unsafe_raw_rel(raw_target, "symlink target")?;
    if Path::new(raw_target).is_absolute() {
        return Err(invalid_archive(format!(
            "unsafe symlink target: {raw_target}"
        )));
    }
    let mut resolved = entry_rel.parent().unwrap_or(Path::new("")).to_path_buf();
    for comp in Path::new(raw_target).components() {
        match comp {
            Component::Normal(seg) => resolved.push(seg),
            Component::CurDir => {}
            Component::ParentDir if !resolved.pop() => {
                return Err(invalid_archive(format!(
                    "symlink escapes extraction root: {raw_target}"
                )));
            }
            Component::ParentDir => {}
            Component::RootDir | Component::Prefix(_) => {
                return Err(invalid_archive(format!(
                    "invalid symlink target prefix: {raw_target}"
                )));
            }
        }
    }
    Ok(PathBuf::from(raw_target))
}

#[cfg(test)]
mod tests;
