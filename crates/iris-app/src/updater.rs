//! Headless client auto-update controller (`crates/iris-app/src/updater.rs`).
//!
//! Coordinates [`iris_updater::UpdaterHandle`], periodic 12h check scheduling,
//! and pure UI state transitions without touching GPUI or windowing types.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedReceiver;
use iris_core::locale::UiLocale;
use iris_core::settings::AutoUpdateMode;
pub use iris_updater::{
    FallbackReason as UpdaterFallbackReason, RelaunchError as UpdaterRelaunchError,
    ReplacementCapability as UpdaterReplacementCapability, UpdaterErrorKind as UpdaterFailureKind,
};
use iris_updater::{
    FallbackReason, RelaunchError, StagedUpdate, UpdaterConfig, UpdaterErrorKind, UpdaterEvent,
    UpdaterHandle, UpdaterState, spawn_in_place_relaunch,
};

pub const AUTO_CHECK_INTERVAL: Duration = Duration::from_secs(12 * 3600);

/// Localizes a structured updater fallback reason for Settings descriptions and toasts.
pub fn format_fallback_reason(loc: UiLocale, reason: &FallbackReason) -> String {
    match reason {
        FallbackReason::CannotLocateExecutable => loc
            .pick(
                "无法定位当前可执行文件路径",
                "Cannot locate the current executable path",
            )
            .into(),
        FallbackReason::NotMacAppBundle => loc
            .pick(
                "当前未从标准 .app 应用包启动，请手动下载安装包升级",
                "Not launched from a standard .app bundle; download the update manually",
            )
            .into(),
        FallbackReason::MacReadOnlyDiskImage => loc
            .pick(
                "当前正从只读磁盘映像 (.dmg) 运行，请先将 Iris 拖入「应用程序」文件夹",
                "Running from a read-only disk image (.dmg); drag Iris into Applications first",
            )
            .into(),
        FallbackReason::MacAppTranslocation => loc
            .pick(
                "当前处于系统应用隔离目录，请先将 Iris 移动至「应用程序」文件夹",
                "Running under macOS App Translocation; move Iris into Applications first",
            )
            .into(),
        FallbackReason::CannotResolveInstallDir => loc
            .pick(
                "无法解析当前应用安装目录",
                "Cannot resolve the current installation directory",
            )
            .into(),
        FallbackReason::InstallDirNotWritable => loc
            .pick(
                "当前安装目录无写入权限，无法自动覆盖更新",
                "Installation directory is not writable for automatic replacement",
            )
            .into(),
        FallbackReason::UnsupportedPlatform => loc
            .pick(
                "当前平台环境不支持原地替换可执行文件",
                "In-place executable replacement is not supported on this platform",
            )
            .into(),
        FallbackReason::UnsignedRelease => loc
            .pick(
                "此版本未提供经签名校验的自动更新包，请前往发布页下载",
                "This release has no signed auto-update package; download it from the release page",
            )
            .into(),
        FallbackReason::NoPlatformAsset => loc
            .pick(
                "当前平台未提供自动更新安装包，请前往发布页下载",
                "No auto-update package is available for this platform; download from the release page",
            )
            .into(),
        FallbackReason::Custom(text) => text.clone(),
    }
}

/// Localizes a structured [`UpdaterState::Error`] for Settings and error toasts.
pub fn format_updater_error(loc: UiLocale, kind: &UpdaterErrorKind, detail: &str) -> String {
    match kind {
        UpdaterErrorKind::SpawnCheckThread => match loc {
            UiLocale::ZhHans => format!("无法启动后台更新线程：{detail}"),
            UiLocale::En => format!("Failed to start update check thread: {detail}"),
        },
        UpdaterErrorKind::SpawnDownloadThread => match loc {
            UiLocale::ZhHans => format!("无法启动更新下载线程：{detail}"),
            UiLocale::En => format!("Failed to start update download thread: {detail}"),
        },
        UpdaterErrorKind::InvalidCurrentVersion => match loc {
            UiLocale::ZhHans => format!("当前版本号格式无效：{detail}"),
            UiLocale::En => format!("Invalid current version format: {detail}"),
        },
        UpdaterErrorKind::CheckFailed => match loc {
            UiLocale::ZhHans => format!("检查更新失败：{detail}"),
            UiLocale::En => format!("Update check failed: {detail}"),
        },
        UpdaterErrorKind::CacheDirUnavailable => loc
            .pick(
                "无法解析本地更新缓存目录",
                "Failed to resolve the local update cache directory",
            )
            .into(),
        UpdaterErrorKind::DownloadHttpStatus(code) => match loc {
            UiLocale::ZhHans => format!("下载更新包失败：服务器返回 HTTP {code}"),
            UiLocale::En => format!("Update download failed: server returned HTTP {code}"),
        },
        UpdaterErrorKind::ArchiveTooLarge => loc
            .pick(
                "下载更新包失败：更新包大小超过 256 MiB 安全上限",
                "Update download failed: archive exceeds 256 MiB safety limit",
            )
            .into(),
        UpdaterErrorKind::DownloadCancelled => loc
            .pick("更新下载已取消", "Update download cancelled")
            .into(),
        UpdaterErrorKind::DownloadTimeout => loc
            .pick(
                "下载更新包超时，请稍后重试",
                "Update download timed out; please try again later",
            )
            .into(),
        UpdaterErrorKind::SizeMismatch => match loc {
            UiLocale::ZhHans => format!("更新包字节数不完整：{detail}"),
            UiLocale::En => format!("Update archive size mismatch: {detail}"),
        },
        UpdaterErrorKind::Sha256Mismatch => loc
            .pick(
                "更新包 SHA-256 校验失败，已丢弃文件",
                "Update archive SHA-256 verification failed; file discarded",
            )
            .into(),
        UpdaterErrorKind::InvalidArchive => match loc {
            UiLocale::ZhHans => format!("更新包校验失败：{detail}"),
            UiLocale::En => format!("Invalid update archive: {detail}"),
        },
        UpdaterErrorKind::CodeSignatureInvalid => loc
            .pick(
                "新版本 Iris.app 代码签名完整性校验未通过",
                "Updated Iris.app code signature verification failed",
            )
            .into(),
        UpdaterErrorKind::DownloadOrVerifyFailed => match loc {
            UiLocale::ZhHans => format!("下载或校验更新包失败：{detail}"),
            UiLocale::En => format!("Failed to download or verify update package: {detail}"),
        },
    }
}

/// Localizes a [`RelaunchError`] returned by [`spawn_in_place_relaunch`].
pub fn format_relaunch_error(loc: UiLocale, err: &anyhow::Error) -> String {
    if let Some(relaunch) = err.downcast_ref::<RelaunchError>() {
        return match relaunch {
            RelaunchError::MissingOrMismatchedMacPayload => loc
                .pick(
                    "macOS 更新暂存包不存在或类型不匹配",
                    "Staged macOS update bundle is missing or mismatched",
                )
                .into(),
            RelaunchError::MissingOrMismatchedWindowsSetupPayload => loc
                .pick(
                    "Windows 安装更新包不存在或类型不匹配",
                    "Staged Windows installer is missing or mismatched",
                )
                .into(),
            RelaunchError::MissingOrMismatchedWindowsPortablePayload => loc
                .pick(
                    "Windows 便携更新目录不存在或类型不匹配",
                    "Staged Windows portable directory is missing or mismatched",
                )
                .into(),
            RelaunchError::UnsupportedTarget(reason) => format_fallback_reason(loc, reason),
            RelaunchError::SpawnMacHelperFailed(detail) => match loc {
                UiLocale::ZhHans => format!("启动 macOS 原地替换后台进程失败：{detail}"),
                UiLocale::En => format!("Failed to launch macOS in-place update helper: {detail}"),
            },
            RelaunchError::SpawnWindowsHelperFailed(detail) => match loc {
                UiLocale::ZhHans => format!("启动 Windows 原地更新辅助进程失败：{detail}"),
                UiLocale::En => {
                    format!("Failed to launch Windows in-place update helper: {detail}")
                }
            },
            RelaunchError::WindowsHelperOnlyOnWindows => loc
                .pick(
                    "Windows 更新辅助脚本仅在 Windows 平台可用",
                    "Windows update swap helper is only available on Windows",
                )
                .into(),
        };
    }
    match loc {
        UiLocale::ZhHans => format!("启动原地更新失败：{err}"),
        UiLocale::En => format!("Failed to start in-place update: {err}"),
    }
}

/// A manual result belongs to its requesting window even after focus moves.
/// A background announcement goes to the most recently focused live window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdaterToast {
    initiator: Option<u64>,
    message: String,
    is_error: bool,
}

impl UpdaterToast {
    pub fn for_window(&self, window_id: u64, is_mru: bool) -> Option<(String, bool)> {
        let recipient = self.initiator.map_or(is_mru, |id| id == window_id);
        recipient.then(|| (self.message.clone(), self.is_error))
    }
}

/// Domain delta produced when an [`UpdaterEvent`] updates [`UpdaterController`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdaterTransition {
    pub titlebar_visible_changed: bool,
    pub state_changed: bool,
    pub toast: Option<UpdaterToast>,
}

impl UpdaterTransition {
    pub(crate) fn between(previous: &UpdaterState, next: &UpdaterState) -> Self {
        let state_changed = previous != next;
        Self {
            titlebar_visible_changed: state_changed
                && (shows_in_titlebar(previous) || shows_in_titlebar(next)),
            state_changed,
            toast: None,
        }
    }
}

/// Outcome of requesting immediate application replacement and restart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateApplyAction {
    /// Detached OS swapper process has been spawned; caller should run normal shutdown & quit.
    SpawnedInPlace { version: String },
    /// Running from a read-only volume or non-writable directory; reveal the verified payload.
    RevealStaged { path: PathBuf, reason: String },
    /// No verified staged update is currently ready, or spawning failed.
    Unavailable(String),
}

/// Only the completed background check can authorize the corresponding
/// handoff. An identical download after cancellation has a different ticket.
pub struct RelaunchCheck {
    staged: Arc<StagedUpdate>,
    result: Result<(), (UpdaterErrorKind, String)>,
}

enum RelaunchState {
    Idle,
    Verifying(Arc<StagedUpdate>),
    /// The detached swapper has already been spawned. Never launch a second one.
    Relaunching,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActiveJob {
    id: u64,
    /// None for a scheduled check or a download started by policy.
    initiator: Option<u64>,
}

pub struct UpdaterController {
    mode: AutoUpdateMode,
    state: UpdaterState,
    relaunch: RelaunchState,
    handle: UpdaterHandle,
    rx: Option<UnboundedReceiver<UpdaterEvent>>,
    last_auto_check: Option<Instant>,
    locale: UiLocale,
    active_job: Option<ActiveJob>,
}

impl UpdaterController {
    /// Production controller wired to GitHub Releases and `<data_dir>/updates`.
    pub fn live(mode: AutoUpdateMode) -> Self {
        Self::with_config(UpdaterConfig::production(), mode)
    }

    /// Disposable UI tests can check a local manifest but cannot stage or install software.
    #[cfg(any(test, debug_assertions, feature = "devtools"))]
    pub fn loopback(port: u16, mode: AutoUpdateMode) -> Self {
        Self::with_config(
            UpdaterConfig {
                current_version: env!("CARGO_PKG_VERSION").into(),
                latest_json_url: format!("http://127.0.0.1:{port}/latest.json"),
                github_api_latest_url: String::new(),
                updates_root: None,
                install_target: iris_updater::InstallTargetKind::Unsupported {
                    reason: FallbackReason::UnsupportedPlatform,
                },
                platform_target: None,
                allow_loopback_http: true,
                manifest_keys: Vec::new(),
            },
            mode,
        )
    }

    pub fn with_config(config: UpdaterConfig, mode: AutoUpdateMode) -> Self {
        let (handle, rx) = UpdaterHandle::new(config);
        Self {
            mode,
            state: UpdaterState::Idle,
            relaunch: RelaunchState::Idle,
            handle,
            rx: Some(rx),
            last_auto_check: None,
            locale: UiLocale::default(),
            active_job: None,
        }
    }

    pub fn set_locale(&mut self, locale: UiLocale) {
        self.locale = locale;
    }

    pub fn take_receiver(&mut self) -> Option<UnboundedReceiver<UpdaterEvent>> {
        self.rx.take()
    }

    pub fn state(&self) -> &UpdaterState {
        &self.state
    }

    pub fn is_busy(&self) -> bool {
        // The worker releases its slot before the terminal event reaches the UI.
        // Keep the request reserved until that event is accepted or revoked.
        self.active_job.is_some() || !matches!(self.relaunch, RelaunchState::Idle)
    }

    /// Apply one accepted preference change. Replaying the same snapshot cannot
    /// cancel a later manual request or cause another window to repeat a check.
    pub fn set_mode(&mut self, mode: AutoUpdateMode, now: Instant) -> bool {
        if self.mode == mode {
            return false;
        }
        self.mode = mode;
        match mode {
            AutoUpdateMode::Off => self.cancel_and_reset(),
            AutoUpdateMode::NotifyOnly
                if self.active_job.is_some_and(|job| job.initiator.is_none()) =>
            {
                if let UpdaterState::Downloading { info, .. } = &self.state {
                    self.active_job = None;
                    self.handle.cancel();
                    self.state = UpdaterState::Available {
                        info: info.clone(),
                        replacement: UpdaterReplacementCapability::InPlace,
                    };
                }
            }
            _ if self.is_busy() => {}
            _ if matches!(
                self.state,
                UpdaterState::Available { .. }
                    | UpdaterState::Error {
                        retry_info: Some(_),
                        ..
                    }
            ) =>
            {
                if mode == AutoUpdateMode::AutoDownload {
                    self.start_download(None);
                }
            }
            _ => {
                self.check_for_updates(None, now);
            }
        }
        true
    }

    /// Manual checks bypass the schedule, including when automatic updates are off.
    pub fn check_for_updates(&mut self, initiator: Option<u64>, now: Instant) -> bool {
        let manual = initiator.is_some();
        if self.is_busy() || (!manual && matches!(self.state, UpdaterState::ReadyToRestart { .. }))
        {
            return false;
        }
        if !manual
            && (self.mode == AutoUpdateMode::Off
                || self
                    .last_auto_check
                    .is_some_and(|prev| now.saturating_duration_since(prev) < AUTO_CHECK_INTERVAL))
        {
            return false;
        }
        let Some(id) = self.handle.start_check(manual) else {
            return false;
        };
        self.active_job = Some(ActiveJob { id, initiator });
        if !manual {
            self.last_auto_check = Some(now);
        }
        true
    }

    /// Explicit download or retry requested by a user.
    pub fn download_available(&mut self, initiator: u64) -> bool {
        self.start_download(Some(initiator))
    }

    fn start_download(&mut self, initiator: Option<u64>) -> bool {
        let manual = initiator.is_some();
        if self.is_busy() {
            return false;
        }
        let info = match &self.state {
            UpdaterState::Available { info, replacement } if replacement.can_replace_in_place() => {
                info
            }
            UpdaterState::Error {
                retry_info: Some(info),
                ..
            } if manual
                || self
                    .handle
                    .config()
                    .install_target
                    .replacement_capability()
                    .can_replace_in_place() =>
            {
                info
            }
            _ => return false,
        };
        if info.asset.is_none() {
            return false;
        }
        let Some(id) = self.handle.start_download(info.clone(), manual) else {
            return false;
        };
        self.active_job = Some(ActiveJob { id, initiator });
        self.state = UpdaterState::downloading(info.clone());
        true
    }

    /// Apply only events for the current request. Discovery and download have
    /// distinct IDs so policy can change while a check is in flight.
    pub fn apply_event(&mut self, event: UpdaterEvent) -> UpdaterTransition {
        let UpdaterEvent::StateChanged {
            job_id,
            state: next,
        } = event;
        let Some(job) = self.active_job.filter(|job| job.id == job_id) else {
            return UpdaterTransition::default();
        };
        if !matches!(
            next,
            UpdaterState::Checking { .. } | UpdaterState::Downloading { .. }
        ) {
            self.active_job = None;
        }
        let previous = std::mem::replace(&mut self.state, next);
        if self.mode == AutoUpdateMode::AutoDownload
            && matches!(self.state, UpdaterState::Available { .. })
        {
            // The policy owns this new download even when a user initiated discovery.
            self.start_download(None);
        }
        let loc = self.locale;
        let toast = match &self.state {
            UpdaterState::UpToDate {
                current_version,
                manual: true,
            } => Some((
                match loc {
                    UiLocale::ZhHans => format!("当前已是最新版本 v{current_version}"),
                    UiLocale::En => format!("Already up to date (v{current_version})"),
                },
                false,
            )),
            UpdaterState::Available { info, replacement } => {
                let ver = &info.version;
                let msg = if replacement.can_replace_in_place() {
                    match loc {
                        UiLocale::ZhHans => {
                            format!("发现新版本 v{ver}，可在标题栏或设置中一键下载更新")
                        }
                        UiLocale::En => format!(
                            "Version v{ver} is available — download from the titlebar or Settings"
                        ),
                    }
                } else {
                    match loc {
                        UiLocale::ZhHans => format!("发现新版本 v{ver}，可在设置中查看更新详情"),
                        UiLocale::En => {
                            format!("Version v{ver} is available — check Settings for details")
                        }
                    }
                };
                Some((msg, false))
            }
            UpdaterState::ReadyToRestart {
                info,
                staged,
                replacement,
            } => {
                let ver = &info.version;
                let msg = if replacement.can_replace_in_place() {
                    if staged.used_delta {
                        match loc {
                            UiLocale::ZhHans => {
                                format!(
                                    "新版本 v{ver} 已通过增量更新准备就绪，点击标题栏即可重启完成更新"
                                )
                            }
                            UiLocale::En => format!(
                                "Version v{ver} is ready via incremental update — click the titlebar to restart"
                            ),
                        }
                    } else {
                        match loc {
                            UiLocale::ZhHans => {
                                format!("新版本 v{ver} 已准备就绪，点击标题栏即可重启完成更新")
                            }
                            UiLocale::En => format!(
                                "Version v{ver} is ready — click the titlebar to restart and update"
                            ),
                        }
                    }
                } else {
                    match loc {
                        UiLocale::ZhHans => {
                            format!("新版本 v{ver} 已下载校验完成，请在设置中定位更新包")
                        }
                        UiLocale::En => format!(
                            "Version v{ver} verified — reveal the package in Settings to install"
                        ),
                    }
                };
                Some((msg, false))
            }
            UpdaterState::Error {
                kind,
                message,
                manual: true,
                ..
            } => Some((format_updater_error(loc, kind, message), true)),
            _ => None,
        };

        UpdaterTransition {
            toast: toast.map(|(message, is_error)| UpdaterToast {
                initiator: job.initiator,
                message,
                is_error,
            }),
            ..UpdaterTransition::between(&previous, &self.state)
        }
    }

    /// Reserve this request before returning the blocking checks to the caller's
    /// background executor. Repeated clicks cannot launch multiple swappers.
    pub fn prepare_relaunch(
        &mut self,
    ) -> Result<impl FnOnce() -> RelaunchCheck + Send + 'static + use<>, String> {
        if self.is_busy() {
            return Err(self
                .locale
                .pick("正在执行更新任务，请稍候…", "Update task already running…")
                .into());
        }
        let UpdaterState::ReadyToRestart { staged, .. } = &self.state else {
            return Err(self
                .locale
                .pick("当前没有已就绪的更新包", "No staged update is ready")
                .into());
        };
        let staged = Arc::new(staged.clone());
        self.relaunch = RelaunchState::Verifying(staged.clone());
        Ok(move || RelaunchCheck {
            result: staged.verify_for_handoff(),
            staged,
        })
    }

    fn current_verification(&self, checked: &RelaunchCheck) -> bool {
        matches!(&self.relaunch, RelaunchState::Verifying(expected) if Arc::ptr_eq(expected, &checked.staged))
    }

    /// Release only the completed in-place verification whose quit approval expired.
    /// Keep the staged update ready for a fresh check after user confirmation.
    pub fn defer_relaunch(&mut self, checked: &RelaunchCheck) -> bool {
        if !self.current_verification(checked)
            || checked.result.is_err()
            || !matches!(&self.state, UpdaterState::ReadyToRestart { replacement, .. } if replacement.can_replace_in_place())
        {
            return false;
        }
        self.relaunch = RelaunchState::Idle;
        true
    }

    /// A cancelled or superseded request must never reveal a path or quit.
    pub fn finish_relaunch(
        &mut self,
        checked: RelaunchCheck,
    ) -> Option<(UpdateApplyAction, UpdaterTransition)> {
        if !self.current_verification(&checked) {
            return None;
        }
        let loc = self.locale;
        let UpdaterState::ReadyToRestart {
            info,
            staged,
            replacement,
        } = &self.state
        else {
            self.relaunch = RelaunchState::Idle;
            return None;
        };
        if let Err((kind, message)) = checked.result {
            self.relaunch = RelaunchState::Idle;
            let toast = loc.pick(
                "已下载的更新包未通过复核，请重新下载。当前应用未更改。",
                "The downloaded update failed verification. Download it again. The current app is unchanged.",
            );
            let next = UpdaterState::Error {
                kind,
                message,
                retry_info: Some(info.clone()),
                manual: true,
            };
            let titlebar_visible_changed =
                shows_in_titlebar(&self.state) || shows_in_titlebar(&next);
            self.state = next;
            return Some((
                UpdateApplyAction::Unavailable(toast.into()),
                UpdaterTransition {
                    titlebar_visible_changed,
                    state_changed: true,
                    toast: None,
                },
            ));
        }
        if !replacement.can_replace_in_place() {
            self.relaunch = RelaunchState::Idle;
            return Some((
                UpdateApplyAction::RevealStaged {
                    path: staged.payload_path.clone(),
                    reason: replacement
                        .fallback_reason()
                        .map(|r| format_fallback_reason(loc, r))
                        .unwrap_or_else(|| {
                            loc.pick(
                                "已定位下载完成的更新包，请手动完成替换",
                                "Update package revealed; please replace the app manually",
                            )
                            .into()
                        }),
                },
                UpdaterTransition::default(),
            ));
        }
        match spawn_in_place_relaunch(&self.handle.config().install_target, staged) {
            Ok(()) => {
                self.relaunch = RelaunchState::Relaunching;
                Some((
                    UpdateApplyAction::SpawnedInPlace {
                        version: info.version.clone(),
                    },
                    UpdaterTransition::default(),
                ))
            }
            Err(err) => {
                self.relaunch = RelaunchState::Idle;
                Some((
                    UpdateApplyAction::Unavailable(format_relaunch_error(loc, &err)),
                    UpdaterTransition::default(),
                ))
            }
        }
    }

    /// Invalidate queued events and verification immediately, even if the
    /// worker is finishing a blocking platform operation.
    fn cancel_and_reset(&mut self) {
        self.active_job = None;
        self.handle.cancel();
        self.last_auto_check = None;
        if !matches!(self.relaunch, RelaunchState::Relaunching) {
            self.relaunch = RelaunchState::Idle;
        }
        self.state = UpdaterState::Idle;
    }

    /// Only application shutdown waits for the singleton worker to exit.
    pub fn shutdown(&mut self) {
        self.cancel_and_reset();
        self.handle.shutdown();
    }
}

fn shows_in_titlebar(state: &UpdaterState) -> bool {
    matches!(
        state,
        UpdaterState::Available { .. }
            | UpdaterState::Downloading { .. }
            | UpdaterState::ReadyToRestart { .. }
    )
}

#[cfg(test)]
pub(crate) static APP_UPDATER_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use iris_core::settings::AutoUpdateMode;
    use iris_updater::{
        FallbackReason, InstallTargetKind, ReleaseAssetSpec, ReleaseUpdateInfo,
        ReplacementCapability, StagedUpdate, TargetAssetKind, UpdaterConfig, UpdaterEvent,
        UpdaterState,
    };

    use super::{
        APP_UPDATER_TEST_LOCK, AUTO_CHECK_INTERVAL, RelaunchState, UpdateApplyAction,
        UpdaterController, UpdaterTransition,
    };

    fn wait_for_app_updater_idle() {
        let deadline = Instant::now() + Duration::from_secs(5);
        while iris_base::rt::live_threads(iris_base::rt::ThreadRole::AppUpdater) > 0 {
            assert!(Instant::now() < deadline, "AppUpdater thread did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn test_release() -> ReleaseUpdateInfo {
        ReleaseUpdateInfo {
            version: "0.0.5".into(),
            tag: "v0.0.5".into(),
            html_url: "http://127.0.0.1/release".into(),
            notes: String::new(),
            published_at: None,
            asset: Some(ReleaseAssetSpec {
                name: "iris-setup.exe".into(),
                url: "http://127.0.0.1/iris-setup.exe".into(),
                sha256: "00".repeat(32),
                size: Some(1024),
                kind: TargetAssetKind::WindowsSetupExe,
            }),
            delta: None,
        }
    }

    fn offline_controller(mode: AutoUpdateMode) -> UpdaterController {
        UpdaterController::with_config(
            UpdaterConfig {
                current_version: "0.0.4".into(),
                latest_json_url: String::new(),
                github_api_latest_url: String::new(),
                updates_root: None,
                install_target: InstallTargetKind::Unsupported {
                    reason: FallbackReason::UnsupportedPlatform,
                },
                platform_target: None,
                allow_loopback_http: false,
                manifest_keys: Vec::new(),
            },
            mode,
        )
    }

    #[test]
    fn updater_controller_transitions_schedule_throttling_and_readonly_reveal_fallback() {
        let _serial = APP_UPDATER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        wait_for_app_updater_idle();
        let mut ctrl = offline_controller(AutoUpdateMode::Off);
        let t0 = Instant::now();
        assert!(!ctrl.check_for_updates(None, t0));
        assert!(ctrl.set_mode(AutoUpdateMode::AutoDownload, t0));
        wait_for_app_updater_idle();
        assert!(
            !ctrl.check_for_updates(Some(1), t0),
            "the terminal event is still queued"
        );
        let info = test_release();
        let staging_dir =
            std::env::temp_dir().join(format!("iris-upd-reveal-{}", std::process::id()));
        std::fs::create_dir(&staging_dir).unwrap();
        let mut staged = StagedUpdate {
            version: "0.0.5".into(),
            kind: TargetAssetKind::WindowsSetupExe,
            staging_dir: staging_dir.clone(),
            payload_path: staging_dir.join("installer.exe"),
            payload_sha256: "9b8db510ef42b8ed54a3712636fda55a4f8cfcd5493e20b74ab00cd4f3979f2d"
                .into(),
            used_delta: false,
            deleted_rel_paths: Vec::new(),
        };
        std::fs::write(&staged.payload_path, b"MZ").unwrap();
        let active_job_id = ctrl.active_job.expect("check started job 1").id;
        // Background check transitions that never appear in the titlebar must not trigger titlebar repaints.
        let hidden = ctrl.apply_event(UpdaterEvent::StateChanged {
            job_id: active_job_id,
            state: UpdaterState::Checking { manual: false },
        });
        assert!(!hidden.titlebar_visible_changed);
        assert!(hidden.state_changed);

        let ready = UpdaterState::ReadyToRestart {
            info: info.clone(),
            staged: staged.clone(),
            replacement: ReplacementCapability::Manual(FallbackReason::Custom(
                "只读测试目录".into(),
            )),
        };
        let delta = ctrl.apply_event(UpdaterEvent::StateChanged {
            job_id: active_job_id,
            state: ready.clone(),
        });
        assert!(delta.titlebar_visible_changed);
        assert!(delta.state_changed);
        let announcement = delta.toast.unwrap();
        assert!(announcement.for_window(2, true).is_some());
        assert!(announcement.for_window(1, false).is_none());

        let stale = ctrl.prepare_relaunch().unwrap();
        assert!(ctrl.prepare_relaunch().is_err());
        assert!(ctrl.set_mode(AutoUpdateMode::Off, t0));
        ctrl.state = ready;
        let verify = ctrl.prepare_relaunch().unwrap();
        assert_eq!(ctrl.finish_relaunch(stale()), None);
        assert!(ctrl.is_busy());
        assert_eq!(
            ctrl.finish_relaunch(verify()),
            Some((
                UpdateApplyAction::RevealStaged {
                    path: staged.payload_path.clone(),
                    reason: "只读测试目录".into(),
                },
                UpdaterTransition::default(),
            ))
        );
        assert!(!ctrl.is_busy());

        // A draft can change during verification. A late completion must not
        // release a newer request, even if both verify the same payload.
        ctrl.state = UpdaterState::ReadyToRestart {
            info: info.clone(),
            staged: staged.clone(),
            replacement: ReplacementCapability::InPlace,
        };
        let first = ctrl.prepare_relaunch().unwrap()();
        assert!(ctrl.defer_relaunch(&first));
        assert!(!ctrl.is_busy());
        let next = ctrl.prepare_relaunch().unwrap()();
        assert!(!ctrl.defer_relaunch(&first));
        assert!(ctrl.is_busy());
        assert_eq!(ctrl.finish_relaunch(first), None);
        assert!(ctrl.defer_relaunch(&next));
        assert!(matches!(ctrl.state(), UpdaterState::ReadyToRestart { .. }));

        // Damage discovered on click prevents either revealing a broken app
        // or starting the helper. Keep the signed release for a retry.
        staged.kind = TargetAssetKind::MacAppZip;
        staged.payload_path = staging_dir.join("extracted/Iris.app");
        std::fs::create_dir_all(&staged.payload_path).unwrap();
        for replacement in [
            ReplacementCapability::Manual(FallbackReason::UnsupportedPlatform),
            ReplacementCapability::InPlace,
        ] {
            ctrl.state = UpdaterState::ReadyToRestart {
                info: info.clone(),
                staged: staged.clone(),
                replacement,
            };
            let checked = ctrl.prepare_relaunch().unwrap()();
            assert!(!ctrl.defer_relaunch(&checked));
            let (action, tr) = ctrl.finish_relaunch(checked).expect("relaunch outcome");
            assert!(matches!(
                action,
                UpdateApplyAction::Unavailable(msg) if !msg.is_empty()
            ));
            assert_eq!(
                tr,
                UpdaterTransition {
                    titlebar_visible_changed: true,
                    state_changed: true,
                    toast: None,
                }
            );
            assert_eq!(ctrl.active_job, None);
            assert!(matches!(
                ctrl.state(),
                UpdaterState::Error {
                    kind: iris_updater::UpdaterErrorKind::InvalidArchive,
                    retry_info: Some(retry),
                    manual: true,
                    ..
                } if retry == &info
            ));
            assert!(!ctrl.is_busy());
        }
        wait_for_app_updater_idle();
        assert!(
            ctrl.download_available(1),
            "retry must schedule a new download"
        );
        ctrl.shutdown();
        // Once a swapper is spawned, a setting change cannot release its latch.
        ctrl.relaunch = RelaunchState::Relaunching;
        assert!(ctrl.is_busy());
        assert!(ctrl.prepare_relaunch().is_err());
        assert!(!ctrl.check_for_updates(Some(1), t0));
        assert!(!ctrl.download_available(1));
        ctrl.shutdown();
        assert!(ctrl.is_busy());
        std::fs::remove_dir_all(staging_dir).unwrap();
        wait_for_app_updater_idle();
    }

    #[test]
    fn manual_updater_results_stay_with_the_requesting_window_after_focus_or_close() {
        let _serial = APP_UPDATER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut ctrl = offline_controller(AutoUpdateMode::NotifyOnly);
        let mut rx = ctrl.take_receiver().unwrap();
        let now = Instant::now();
        let (a, b) = (11, 22);
        assert!(ctrl.check_for_updates(Some(a), now));
        assert!(!ctrl.check_for_updates(Some(b), now));
        wait_for_app_updater_idle();
        let check_id = ctrl.active_job.unwrap().id;
        let available = UpdaterState::Available {
            info: test_release(),
            replacement: ReplacementCapability::InPlace,
        };
        let result = ctrl.apply_event(UpdaterEvent::StateChanged {
            job_id: check_id,
            state: available.clone(),
        });
        assert_eq!(ctrl.state(), &available);
        let toast = result.toast.unwrap();
        assert!(toast.for_window(a, false).is_some());
        // B has focus, or is the only window still alive after closing A.
        assert!(toast.for_window(b, true).is_none());

        // The window explicitly requesting the download owns its separate receipt.
        assert!(ctrl.download_available(b));
        assert!(!ctrl.download_available(a));
        wait_for_app_updater_idle();
        let mut receipts = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let Some(toast) = ctrl.apply_event(event).toast {
                receipts.push(toast);
            }
        }
        assert!(matches!(
            ctrl.state(),
            UpdaterState::Error { manual: true, .. }
        ));
        assert_eq!(receipts.len(), 1);
        assert!(receipts[0].for_window(a, true).is_none());
        assert!(matches!(receipts[0].for_window(b, false), Some((_, true))));
    }

    #[test]
    fn updater_uses_current_policy_at_discovery_and_only_revokes_automatic_downloads() {
        use iris_core::settings::AutoUpdateMode::{AutoDownload, NotifyOnly};

        let _serial = APP_UPDATER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let mut ctrl = offline_controller(AutoDownload);
        let mut rx = ctrl.take_receiver().unwrap();
        assert!(ctrl.check_for_updates(None, now));
        let check = ctrl.active_job.unwrap();
        assert!(ctrl.set_mode(NotifyOnly, now));
        assert!(!ctrl.set_mode(NotifyOnly, now));
        assert_eq!(ctrl.active_job, Some(check));
        wait_for_app_updater_idle();
        let available = UpdaterState::Available {
            info: test_release(),
            replacement: ReplacementCapability::InPlace,
        };
        let alert = ctrl.apply_event(UpdaterEvent::StateChanged {
            job_id: check.id,
            state: available.clone(),
        });
        assert!(alert.toast.is_some());
        assert!(!ctrl.is_busy());
        assert!(!ctrl.check_for_updates(None, now + AUTO_CHECK_INTERVAL / 2));
        assert!(ctrl.set_mode(AutoDownload, now));
        let download = ctrl.active_job.unwrap();
        assert!(download.id > check.id && download.initiator.is_none());
        assert!(!ctrl.set_mode(AutoDownload, now));
        assert!(!ctrl.download_available(1));
        assert_eq!(ctrl.active_job, Some(download));
        assert!(ctrl.set_mode(NotifyOnly, now));
        assert_eq!(ctrl.state(), &available);
        assert!(!ctrl.is_busy());

        // A click is an explicit download even if auto-download is enabled later.
        assert!(ctrl.download_available(1));
        let manual = ctrl.active_job.unwrap();
        assert!(manual.id > download.id && manual.initiator == Some(1));
        assert!(ctrl.set_mode(AutoDownload, now));
        assert!(ctrl.set_mode(NotifyOnly, now));
        assert_eq!(ctrl.active_job, Some(manual));
        wait_for_app_updater_idle();
        while let Ok(event) = rx.try_recv() {
            let UpdaterEvent::StateChanged { job_id, .. } = &event;
            let old = *job_id != manual.id;
            let delta = ctrl.apply_event(event);
            if old {
                assert_eq!(delta, UpdaterTransition::default());
            }
        }
        // The fixture has no staging directory. A manual failure stays retryable.
        assert!(matches!(
            ctrl.state(),
            UpdaterState::Error {
                manual: true,
                retry_info: Some(_),
                ..
            }
        ));
        assert!(ctrl.download_available(1));
        assert!(ctrl.active_job.unwrap().id > manual.id);
        ctrl.shutdown();
    }

    #[test]
    fn updater_only_auto_downloads_an_eligible_signed_asset_and_keeps_background_errors_quiet() {
        let _serial = APP_UPDATER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let mut ctrl = offline_controller(AutoUpdateMode::NotifyOnly);
        let mut rx = ctrl.take_receiver().unwrap();
        let mut unsigned = test_release();
        unsigned.asset = None;
        for (info, replacement, eligible) in [
            (unsigned, ReplacementCapability::InPlace, false),
            (
                test_release(),
                ReplacementCapability::Manual(FallbackReason::UnsupportedPlatform),
                false,
            ),
            (test_release(), ReplacementCapability::InPlace, true),
        ] {
            assert!(ctrl.check_for_updates(Some(1), now));
            let check_id = ctrl.active_job.unwrap().id;
            ctrl.set_mode(AutoUpdateMode::AutoDownload, now);
            wait_for_app_updater_idle();
            let delta = ctrl.apply_event(UpdaterEvent::StateChanged {
                job_id: check_id,
                state: UpdaterState::Available { info, replacement },
            });
            if eligible {
                assert_eq!(ctrl.active_job.unwrap().initiator, None);
                assert!(ctrl.active_job.unwrap().id > check_id);
                assert!(matches!(ctrl.state(), UpdaterState::Downloading { .. }));
                assert!(delta.toast.is_none());
            } else {
                assert!(matches!(ctrl.state(), UpdaterState::Available { .. }));
                assert!(!ctrl.is_busy());
                assert!(!ctrl.download_available(1));
            }
        }
        wait_for_app_updater_idle();
        while let Ok(event) = rx.try_recv() {
            assert!(ctrl.apply_event(event).toast.is_none());
        }
        assert!(matches!(
            ctrl.state(),
            UpdaterState::Error { manual: false, .. }
        ));
    }

    #[test]
    fn switching_off_revokes_progress_and_terminal_events_but_allows_a_manual_retry() {
        let _serial = APP_UPDATER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        wait_for_app_updater_idle();
        let mut ctrl = offline_controller(AutoUpdateMode::NotifyOnly);
        let t0 = Instant::now();
        assert!(ctrl.check_for_updates(Some(1), t0));
        let job1 = ctrl.active_job.expect("job 1 active").id;
        let delta = ctrl.apply_event(UpdaterEvent::StateChanged {
            job_id: job1,
            state: UpdaterState::Downloading {
                info: test_release(),
                downloaded_bytes: 512,
                total_bytes: Some(1024),
                is_delta: false,
            },
        });
        assert!(delta.state_changed);
        assert!(delta.titlebar_visible_changed);

        // Turning auto-update off cancels the active job and resets to Idle immediately.
        assert!(ctrl.set_mode(AutoUpdateMode::Off, t0));
        assert_eq!(*ctrl.state(), UpdaterState::Idle);
        assert_eq!(ctrl.active_job, None);
        assert!(!ctrl.set_mode(AutoUpdateMode::Off, t0));

        // Any stale progress event queued before cancellation is dropped while idle.
        let stale = ctrl.apply_event(UpdaterEvent::StateChanged {
            job_id: job1,
            state: UpdaterState::Downloading {
                info: test_release(),
                downloaded_bytes: 768,
                total_bytes: Some(1024),
                is_delta: false,
            },
        });
        assert!(!stale.state_changed);
        assert_eq!(*ctrl.state(), UpdaterState::Idle);

        // Request the next check immediately, even if the old worker is still exiting.
        // Buffered terminal events for job 1 must never overwrite job 2.
        assert!(ctrl.check_for_updates(Some(1), t0));
        let job2 = ctrl.active_job.expect("job 2 active").id;
        assert!(job2 > job1);

        assert!(!ctrl.set_mode(AutoUpdateMode::Off, t0));
        assert_eq!(ctrl.active_job.unwrap().id, job2);
        let stale_up_to_date = ctrl.apply_event(UpdaterEvent::StateChanged {
            job_id: job1,
            state: UpdaterState::UpToDate {
                current_version: "0.0.4".into(),
                manual: true,
            },
        });
        assert!(!stale_up_to_date.state_changed);
        assert!(stale_up_to_date.toast.is_none());
        assert_eq!(*ctrl.state(), UpdaterState::Idle);

        let stale_err = ctrl.apply_event(UpdaterEvent::StateChanged {
            job_id: job1,
            state: UpdaterState::Error {
                kind: iris_updater::UpdaterErrorKind::CheckFailed,
                message: "stale failure".into(),
                retry_info: None,
                manual: true,
            },
        });
        assert!(!stale_err.state_changed);
        assert!(stale_err.toast.is_none());
        assert_eq!(*ctrl.state(), UpdaterState::Idle);

        let fresh = ctrl.apply_event(UpdaterEvent::StateChanged {
            job_id: job2,
            state: UpdaterState::Checking { manual: true },
        });
        assert!(fresh.state_changed);
        assert!(matches!(
            ctrl.state(),
            UpdaterState::Checking { manual: true }
        ));

        // Non-WouldBlock spawn failure tagged with the active job_id is delivered (not swallowed).
        let spawn_err = ctrl.apply_event(UpdaterEvent::StateChanged {
            job_id: job2,
            state: UpdaterState::Error {
                kind: iris_updater::UpdaterErrorKind::SpawnCheckThread,
                message: "os thread limit".into(),
                retry_info: None,
                manual: true,
            },
        });
        assert!(spawn_err.state_changed);
        assert!(matches!(
            spawn_err.toast.unwrap().for_window(1, false),
            Some((_, true))
        ));
        assert!(matches!(
            ctrl.state(),
            UpdaterState::Error {
                kind: iris_updater::UpdaterErrorKind::SpawnCheckThread,
                ..
            }
        ));
        wait_for_app_updater_idle();
        ctrl.set_locale(iris_core::locale::UiLocale::En);
        assert!(ctrl.check_for_updates(Some(1), t0));
        let job3 = ctrl.active_job.unwrap().id;
        let success = ctrl.apply_event(UpdaterEvent::StateChanged {
            job_id: job3,
            state: UpdaterState::UpToDate {
                current_version: "0.0.10".into(),
                manual: true,
            },
        });
        assert_eq!(
            success.toast.unwrap().for_window(1, false),
            Some(("Already up to date (v0.0.10)".into(), false))
        );
        ctrl.shutdown();
        wait_for_app_updater_idle();
    }

    #[test]
    fn buffered_job1_events_in_rx_are_dropped_after_cancel_and_job2_start() {
        let _serial = APP_UPDATER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        wait_for_app_updater_idle();
        let mut ctrl = offline_controller(AutoUpdateMode::NotifyOnly);
        let mut rx = ctrl.take_receiver().expect("receiver");
        let t0 = Instant::now();

        // Job #1 runs to completion and buffers Checking + Error(CheckFailed) in `rx`,
        // without the UI having drained `rx` yet.
        assert!(ctrl.check_for_updates(Some(1), t0));
        let job1 = ctrl.active_job.expect("job 1 active").id;
        wait_for_app_updater_idle();

        // User resets (e.g. AutoUpdateMode::Off) and immediately starts manual Job #2 before `rx` drains.
        assert!(ctrl.set_mode(AutoUpdateMode::Off, t0));
        assert!(ctrl.check_for_updates(Some(1), t0));
        let job2 = ctrl.active_job.expect("job 2 active").id;
        assert!(job2 > job1);
        wait_for_app_updater_idle();

        let mut dropped_job1 = 0usize;
        let mut applied_job2 = 0usize;
        while let Ok(event) = rx.try_recv() {
            let UpdaterEvent::StateChanged { job_id, .. } = &event;
            let id = *job_id;
            let tr = ctrl.apply_event(event);
            if id == job1 {
                assert!(
                    !tr.state_changed && tr.toast.is_none(),
                    "buffered job 1 event must be dropped after job 2 starts"
                );
                dropped_job1 += 1;
            } else {
                assert_eq!(id, job2);
                assert!(tr.state_changed);
                applied_job2 += 1;
            }
        }
        assert!(dropped_job1 >= 2, "expected buffered job 1 events in rx");
        assert!(applied_job2 >= 2, "expected job 2 events in rx");
        assert!(matches!(
            ctrl.state(),
            UpdaterState::Error {
                kind: iris_updater::UpdaterErrorKind::CheckFailed,
                manual: true,
                ..
            }
        ));

        // A second terminal event carrying the last completed ID cannot revive the job.
        let ignored = ctrl.apply_event(UpdaterEvent::StateChanged {
            job_id: job2,
            state: UpdaterState::Checking { manual: true },
        });
        assert_eq!(ignored, UpdaterTransition::default());
        assert!(!ctrl.is_busy());
    }

    #[test]
    fn localized_updater_messages_avoid_cjk_in_english() {
        use iris_core::locale::UiLocale;
        use iris_updater::{FallbackReason, RelaunchError, UpdaterErrorKind};

        use super::{format_fallback_reason, format_relaunch_error, format_updater_error};

        let has_cjk = |s: &str| s.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
        for reason in [
            FallbackReason::CannotLocateExecutable,
            FallbackReason::NotMacAppBundle,
            FallbackReason::MacReadOnlyDiskImage,
            FallbackReason::MacAppTranslocation,
            FallbackReason::CannotResolveInstallDir,
            FallbackReason::InstallDirNotWritable,
            FallbackReason::UnsupportedPlatform,
            FallbackReason::UnsignedRelease,
            FallbackReason::NoPlatformAsset,
        ] {
            let en = format_fallback_reason(UiLocale::En, &reason);
            let zh = format_fallback_reason(UiLocale::ZhHans, &reason);
            assert!(!en.is_empty() && !has_cjk(&en), "unexpected CJK in: {en}");
            assert!(has_cjk(&zh), "expected Chinese localization in: {zh}");
        }

        let err_en = format_updater_error(
            UiLocale::En,
            &UpdaterErrorKind::Sha256Mismatch,
            "SHA-256 mismatch",
        );
        assert!(!has_cjk(&err_en));
        let relaunch_err = anyhow::Error::new(RelaunchError::MissingOrMismatchedMacPayload);
        let relaunch_en = format_relaunch_error(UiLocale::En, &relaunch_err);
        assert!(!has_cjk(&relaunch_en));
        let relaunch_zh = format_relaunch_error(UiLocale::ZhHans, &relaunch_err);
        assert!(has_cjk(&relaunch_zh));
    }
}
