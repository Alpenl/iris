//! Client release update discovery, streaming SHA-256 verification, background
//! archive staging, and in-place self-replacement across macOS and Windows.
//!
//! No GPUI or native windowing dependencies live here; `iris-app` drives
//! [`UpdaterHandle`] and translates [`UpdaterEvent`]s into pure domain changes.

mod apply;
mod manifest;

use std::cmp::Ordering;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use iris_base::rt::{CancelToken, ThreadRole, spawn_thread};
use serde::{Deserialize, Serialize};

pub use apply::{
    InstallTargetKind, cleanup_stale_updates, inspect_current_install_target,
    spawn_in_place_relaunch,
};
pub use manifest::{
    DEFAULT_GITHUB_API_LATEST_URL, DEFAULT_LATEST_JSON_URL, PlatformTarget,
    current_platform_target, select_asset_for_target,
};

/// Strict `MAJOR.MINOR.PATCH` semantic version (pre-release suffixes rejected).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch))
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Parses a stable `vX.Y.Z` or `X.Y.Z` release version, rejecting pre-releases (`-rc`, `+meta`).
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let clean = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    if clean.is_empty() || clean.contains('-') || clean.contains('+') {
        return None;
    }
    let mut parts = clean.split('.');
    let parse_part = |s: &str| -> Option<u32> {
        if s.is_empty()
            || (s.len() > 1 && s.starts_with('0'))
            || !s.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        s.parse::<u32>().ok()
    };
    let major = parse_part(parts.next()?)?;
    let minor = parse_part(parts.next()?)?;
    let patch = parse_part(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
    })
}

/// Kind of platform distribution archive selected for update staging.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetAssetKind {
    MacAppZip,
    WindowsSetupExe,
    WindowsPortableZip,
}

/// Verified remote distribution asset metadata for the current host target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseAssetSpec {
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub size: Option<u64>,
    pub kind: TargetAssetKind,
    pub signed: bool,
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
}

/// Downloaded, SHA-256-verified, and pre-extracted update payload ready to swap on restart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedUpdate {
    pub version: String,
    pub tag: String,
    pub html_url: String,
    pub kind: TargetAssetKind,
    pub staging_dir: PathBuf,
    /// Extracted `Iris.app` (macOS), extracted `Iris` dir (Windows portable), or verified `*-setup.exe`.
    pub payload_path: PathBuf,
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
        can_replace_in_place: bool,
        fallback_reason: Option<String>,
    },
    Downloading {
        info: ReleaseUpdateInfo,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    ReadyToRestart {
        info: ReleaseUpdateInfo,
        staged: StagedUpdate,
        can_replace_in_place: bool,
        fallback_reason: Option<String>,
    },
    Error {
        message: String,
        retry_info: Option<ReleaseUpdateInfo>,
        manual: bool,
    },
}

/// Asynchronous event emitted by the `iris-updater` background worker thread.
#[derive(Clone, Debug)]
pub enum UpdaterEvent {
    StateChanged(UpdaterState),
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
}

impl UpdaterConfig {
    pub fn production() -> Self {
        let updates_root = crate::fs_util::data_dir().map(|d| d.join("updates"));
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
        }
    }
}

struct ActiveJob {
    cancel: CancelToken,
}

/// Thread-safe handle managing at most one active `ThreadRole::AppUpdater` background job.
pub struct UpdaterHandle {
    config: UpdaterConfig,
    tx: UnboundedSender<UpdaterEvent>,
    active: Arc<Mutex<Option<ActiveJob>>>,
}

impl UpdaterHandle {
    pub fn new(config: UpdaterConfig) -> (Self, UnboundedReceiver<UpdaterEvent>) {
        let (tx, rx) = unbounded();
        (
            Self {
                config,
                tx,
                active: Arc::new(Mutex::new(None)),
            },
            rx,
        )
    }

    pub fn config(&self) -> &UpdaterConfig {
        &self.config
    }

    pub fn is_busy(&self) -> bool {
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// Starts a non-blocking release check (and optional background download + staging).
    /// Returns `false` if an update check or download is already in flight.
    pub fn start_check(&self, manual: bool, auto_download: bool) -> bool {
        let cancel = CancelToken::new();
        {
            let mut guard = self.active.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.is_some() {
                return false;
            }
            *guard = Some(ActiveJob {
                cancel: cancel.clone(),
            });
        }
        let config = self.config.clone();
        let tx = self.tx.clone();
        let active_slot = self.active.clone();
        let _ = tx.unbounded_send(UpdaterEvent::StateChanged(UpdaterState::Checking {
            manual,
        }));

        let spawned = spawn_thread(ThreadRole::AppUpdater, move || {
            let outcome =
                run_check_and_optional_download(&config, auto_download, manual, &cancel, &tx);
            active_slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if !cancel.is_cancelled() {
                let _ = tx.unbounded_send(UpdaterEvent::StateChanged(outcome));
            }
        });

        if let Err(err) = spawned {
            self.active
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if err.kind() != io::ErrorKind::WouldBlock {
                let _ = self
                    .tx
                    .unbounded_send(UpdaterEvent::StateChanged(UpdaterState::Error {
                        message: format!("无法启动后台更新线程：{err}"),
                        retry_info: None,
                        manual,
                    }));
            }
            return false;
        }
        true
    }

    /// Starts downloading & staging an already-discovered [`ReleaseUpdateInfo`].
    pub fn start_download(&self, info: ReleaseUpdateInfo) -> bool {
        let cancel = CancelToken::new();
        {
            let mut guard = self.active.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.is_some() {
                return false;
            }
            *guard = Some(ActiveJob {
                cancel: cancel.clone(),
            });
        }
        let config = self.config.clone();
        let tx = self.tx.clone();
        let active_slot = self.active.clone();
        let total_bytes = info.asset.as_ref().and_then(|a| a.size);
        let _ = tx.unbounded_send(UpdaterEvent::StateChanged(UpdaterState::Downloading {
            info: info.clone(),
            downloaded_bytes: 0,
            total_bytes,
        }));

        let spawned = spawn_thread(ThreadRole::AppUpdater, move || {
            let outcome = run_download_job(&config, info, true, &cancel, &tx);
            active_slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if !cancel.is_cancelled() {
                let _ = tx.unbounded_send(UpdaterEvent::StateChanged(outcome));
            }
        });

        if let Err(err) = spawned {
            self.active
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if err.kind() != io::ErrorKind::WouldBlock {
                let _ = self
                    .tx
                    .unbounded_send(UpdaterEvent::StateChanged(UpdaterState::Error {
                        message: format!("无法启动更新下载线程：{err}"),
                        retry_info: None,
                        manual: true,
                    }));
            }
            return false;
        }
        true
    }

    /// Cancels any active check/download worker immediately.
    pub fn shutdown(&self) {
        if let Some(job) = self
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            job.cancel.cancel();
        }
    }
}

impl Drop for UpdaterHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_check_and_optional_download(
    config: &UpdaterConfig,
    auto_download: bool,
    manual: bool,
    cancel: &CancelToken,
    tx: &UnboundedSender<UpdaterEvent>,
) -> UpdaterState {
    let Some(current_ver) = parse_semver(&config.current_version) else {
        return UpdaterState::Error {
            message: format!("当前版本号格式无效：{}", config.current_version),
            retry_info: None,
            manual,
        };
    };
    let discovered = match manifest::fetch_latest_release(config, cancel) {
        Ok(rel) => rel,
        Err(err) => {
            log::debug!("update check failed: {err:#}");
            return UpdaterState::Error {
                message: format!("检查更新失败：{err}"),
                retry_info: None,
                manual,
            };
        }
    };
    let Some(remote_ver) = parse_semver(&discovered.version) else {
        return UpdaterState::UpToDate {
            current_version: config.current_version.clone(),
            manual,
        };
    };
    if remote_ver <= current_ver {
        return UpdaterState::UpToDate {
            current_version: config.current_version.clone(),
            manual,
        };
    }

    let (can_replace, fallback_reason) = config.install_target.replacement_capability();
    if auto_download && can_replace && discovered.asset.is_some() {
        let total_bytes = discovered.asset.as_ref().and_then(|a| a.size);
        let _ = tx.unbounded_send(UpdaterEvent::StateChanged(UpdaterState::Downloading {
            info: discovered.clone(),
            downloaded_bytes: 0,
            total_bytes,
        }));
        return run_download_job(config, discovered, manual, cancel, tx);
    }

    UpdaterState::Available {
        info: discovered,
        can_replace_in_place: can_replace,
        fallback_reason,
    }
}

fn run_download_job(
    config: &UpdaterConfig,
    info: ReleaseUpdateInfo,
    manual: bool,
    cancel: &CancelToken,
    tx: &UnboundedSender<UpdaterEvent>,
) -> UpdaterState {
    let Some(ref asset) = info.asset else {
        let (can_replace, fallback_reason) = config.install_target.replacement_capability();
        return UpdaterState::Available {
            info,
            can_replace_in_place: can_replace,
            fallback_reason: fallback_reason
                .or_else(|| Some("当前平台未提供自动更新安装包，请前往发布页下载".into())),
        };
    };
    let Some(ref updates_root) = config.updates_root else {
        return UpdaterState::Error {
            message: "无法解析本地更新缓存目录".into(),
            retry_info: Some(info),
            manual,
        };
    };

    let mut last_emit = Instant::now();
    let progress_info = info.clone();
    let progress_tx = tx.clone();
    let mut on_progress = |downloaded: u64, total: Option<u64>| {
        let now = Instant::now();
        if now.duration_since(last_emit) >= Duration::from_millis(120)
            || total.is_some_and(|t| downloaded >= t)
        {
            last_emit = now;
            let _ =
                progress_tx.unbounded_send(UpdaterEvent::StateChanged(UpdaterState::Downloading {
                    info: progress_info.clone(),
                    downloaded_bytes: downloaded,
                    total_bytes: total,
                }));
        }
    };

    match apply::download_and_stage_update(
        updates_root,
        &info,
        asset,
        config.allow_loopback_http,
        cancel,
        &mut on_progress,
    ) {
        Ok(staged) => {
            let (can_replace, fallback_reason) = config.install_target.replacement_capability();
            UpdaterState::ReadyToRestart {
                info,
                staged,
                can_replace_in_place: can_replace,
                fallback_reason,
            }
        }
        Err(err) => {
            log::warn!("staging client update v{} failed: {err:#}", info.version);
            UpdaterState::Error {
                message: format!("下载或校验更新包失败：{err}"),
                retry_info: Some(info),
                manual,
            }
        }
    }
}

#[cfg(test)]
mod tests;
