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

/// Domain delta produced when an [`UpdaterEvent`] updates [`UpdaterController`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdaterTransition {
    pub titlebar_visible_changed: bool,
    pub state_changed: bool,
    pub toast: Option<(String, bool)>,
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
    /// Detached OS swapper has already been spawned; latch stays held until app exit
    /// (or explicit `cancel_and_reset`) so a second click cannot launch a duplicate swapper.
    Relaunching,
}

pub struct UpdaterController {
    state: UpdaterState,
    relaunch: RelaunchState,
    handle: Option<UpdaterHandle>,
    rx: Option<UnboundedReceiver<UpdaterEvent>>,
    last_auto_check: Option<Instant>,
    locale: UiLocale,
    active_job_id: Option<u64>,
}

impl UpdaterController {
    /// Inactive controller used in deterministic unit tests (`AppModel::from_parts`).
    pub fn disabled() -> Self {
        Self {
            state: UpdaterState::Idle,
            relaunch: RelaunchState::Idle,
            handle: None,
            rx: None,
            last_auto_check: None,
            locale: UiLocale::default(),
            active_job_id: None,
        }
    }

    /// Production controller wired to GitHub Releases and `<data_dir>/updates`.
    pub fn live() -> Self {
        Self::with_config(UpdaterConfig::production())
    }

    /// Custom-configured controller (used by `live()` and loopback contract tests).
    pub fn with_config(config: UpdaterConfig) -> Self {
        let (handle, rx) = UpdaterHandle::new(config);
        Self {
            state: UpdaterState::Idle,
            relaunch: RelaunchState::Idle,
            handle: Some(handle),
            rx: Some(rx),
            last_auto_check: None,
            locale: UiLocale::default(),
            active_job_id: None,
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
        !matches!(self.relaunch, RelaunchState::Idle)
            || self.handle.as_ref().is_some_and(UpdaterHandle::is_busy)
    }

    /// Triggers an update check when `manual` is true or when `mode != Off` and at least
    /// [`AUTO_CHECK_INTERVAL`] has elapsed since the previous automatic check.
    pub fn check_for_updates(&mut self, manual: bool, mode: AutoUpdateMode, now: Instant) -> bool {
        if !matches!(self.relaunch, RelaunchState::Idle) {
            return false;
        }
        let Some(ref handle) = self.handle else {
            return false;
        };
        if matches!(self.state, UpdaterState::ReadyToRestart { .. }) && !manual {
            return false;
        }
        if !manual {
            if mode == AutoUpdateMode::Off {
                return false;
            }
            if self
                .last_auto_check
                .is_some_and(|prev| now.saturating_duration_since(prev) < AUTO_CHECK_INTERVAL)
            {
                return false;
            }
        }
        let auto_download = mode == AutoUpdateMode::AutoDownload;
        let Some(job_id) = handle.start_check(manual, auto_download) else {
            return false;
        };
        self.active_job_id = Some(job_id);
        if !manual {
            self.last_auto_check = Some(now);
        }
        true
    }

    /// Starts downloading & staging a previously discovered update (`Available` or retryable `Error`).
    pub fn download_available(&mut self) -> bool {
        if !matches!(self.relaunch, RelaunchState::Idle) {
            return false;
        }
        let Some(ref handle) = self.handle else {
            return false;
        };
        let candidate = match &self.state {
            UpdaterState::Available { info, .. } => Some(info.clone()),
            UpdaterState::Error {
                retry_info: Some(info),
                ..
            } => Some(info.clone()),
            _ => None,
        };
        let Some(info) = candidate else {
            return false;
        };
        let Some(job_id) = handle.start_download(info) else {
            return false;
        };
        self.active_job_id = Some(job_id);
        true
    }

    /// Applies an incoming worker event onto `self.state` and computes minimal UI invalidations.
    pub fn apply_event(&mut self, event: UpdaterEvent) -> UpdaterTransition {
        let UpdaterEvent::StateChanged {
            job_id,
            state: next,
        } = event;
        if self.active_job_id != Some(job_id) {
            return UpdaterTransition::default();
        }
        let state_changed = self.state != next;
        if state_changed && matches!(self.relaunch, RelaunchState::Verifying(_)) {
            self.relaunch = RelaunchState::Idle;
        }
        let titlebar_visible_changed =
            state_changed && (shows_in_titlebar(&self.state) || shows_in_titlebar(&next));

        let loc = self.locale;
        let toast = match &next {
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

        self.state = next;
        UpdaterTransition {
            titlebar_visible_changed,
            state_changed,
            toast,
        }
    }

    /// Mirrors an externally owned app-level [`UpdaterState`] into a per-window controller
    /// without emitting duplicate toasts.
    pub fn mirror_state(&mut self, next: UpdaterState) -> UpdaterTransition {
        let state_changed = self.state != next;
        if state_changed && matches!(self.relaunch, RelaunchState::Verifying(_)) {
            self.relaunch = RelaunchState::Idle;
        }
        let titlebar_visible_changed =
            state_changed && (shows_in_titlebar(&self.state) || shows_in_titlebar(&next));
        self.state = next;
        UpdaterTransition {
            titlebar_visible_changed,
            state_changed,
            toast: None,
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
            self.active_job_id = None;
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
        let Some(ref handle) = self.handle else {
            self.relaunch = RelaunchState::Idle;
            return Some((
                UpdateApplyAction::Unavailable(
                    loc.pick("更新服务未启用", "Update service is disabled")
                        .into(),
                ),
                UpdaterTransition::default(),
            ));
        };
        match spawn_in_place_relaunch(&handle.config().install_target, staged) {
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

    pub fn shutdown(&self) {
        if let Some(ref handle) = self.handle {
            handle.shutdown();
        }
    }

    /// Cancels any active check/download worker and synchronously resets updater state to `Idle`,
    /// fencing out any stale in-flight events already queued before cancellation. Returns whether
    /// the visible updater state changed.
    pub fn cancel_and_reset(&mut self) -> bool {
        self.shutdown();
        self.relaunch = RelaunchState::Idle;
        self.active_job_id = None;
        let dirty = !matches!(self.state, UpdaterState::Idle);
        self.state = UpdaterState::Idle;
        dirty
    }

    #[cfg(test)]
    pub(crate) fn set_active_job_id_for_test(&mut self, job_id: Option<u64>) {
        self.active_job_id = job_id;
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
mod tests {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use iris_core::settings::AutoUpdateMode;
    use iris_updater::{
        FallbackReason, InstallTargetKind, ReleaseUpdateInfo, ReplacementCapability, StagedUpdate,
        TargetAssetKind, UpdaterConfig, UpdaterEvent, UpdaterState,
    };

    use super::{
        AUTO_CHECK_INTERVAL, RelaunchState, UpdateApplyAction, UpdaterController, UpdaterTransition,
    };

    static APP_UPDATER_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn wait_for_app_updater_idle() {
        let deadline = Instant::now() + Duration::from_secs(5);
        while iris_base::rt::live_threads(iris_base::rt::ThreadRole::AppUpdater) > 0 {
            assert!(Instant::now() < deadline, "AppUpdater thread did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn updater_controller_transitions_schedule_throttling_and_readonly_reveal_fallback() {
        let _serial = APP_UPDATER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        wait_for_app_updater_idle();
        let mut ctrl = UpdaterController::with_config(UpdaterConfig {
            current_version: "0.0.4".into(),
            latest_json_url: String::new(),
            github_api_latest_url: String::new(),
            updates_root: None,
            install_target: InstallTargetKind::Unsupported {
                reason: iris_updater::FallbackReason::Custom("只读测试目录".into()),
            },
            platform_target: None,
            allow_loopback_http: false,
            manifest_keys: Vec::new(),
        });
        let t0 = Instant::now();
        assert!(!ctrl.check_for_updates(false, AutoUpdateMode::Off, t0));
        assert!(ctrl.check_for_updates(false, AutoUpdateMode::AutoDownload, t0));
        // Within 12h auto-check interval, duplicate automatic checks are throttled.
        assert!(!ctrl.check_for_updates(false, AutoUpdateMode::AutoDownload, t0));
        ctrl.shutdown();
        assert!(!ctrl.check_for_updates(
            false,
            AutoUpdateMode::AutoDownload,
            t0 + AUTO_CHECK_INTERVAL / 2,
        ));

        let info = ReleaseUpdateInfo {
            version: "0.0.5".into(),
            tag: "v0.0.5".into(),
            html_url: "https://github.com/Alpenl/iris/releases/tag/v0.0.5".into(),
            notes: String::new(),
            published_at: None,
            asset: None,
            delta: None,
        };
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
        let active_job_id = ctrl.active_job_id.expect("check started job 1");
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
        assert!(delta.toast.is_some());

        let stale = ctrl.prepare_relaunch().unwrap();
        assert!(ctrl.prepare_relaunch().is_err());
        assert!(ctrl.cancel_and_reset());
        ctrl.mirror_state(ready);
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
        ctrl.mirror_state(UpdaterState::ReadyToRestart {
            info: info.clone(),
            staged: staged.clone(),
            replacement: ReplacementCapability::InPlace,
        });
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
            ctrl.set_active_job_id_for_test(Some(99));
            ctrl.mirror_state(UpdaterState::ReadyToRestart {
                info: info.clone(),
                staged: staged.clone(),
                replacement,
            });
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
            assert_eq!(ctrl.active_job_id, None);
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
            ctrl.download_available(),
            "retry must schedule a new download"
        );
        // Once a swapper is spawned (`Relaunching`), `is_busy()` remains latched and duplicate
        // relaunch/check/download requests are blocked until `cancel_and_reset()`.
        ctrl.relaunch = RelaunchState::Relaunching;
        assert!(ctrl.is_busy());
        assert!(ctrl.prepare_relaunch().is_err());
        assert!(!ctrl.check_for_updates(true, AutoUpdateMode::AutoDownload, t0));
        assert!(!ctrl.download_available());
        assert!(ctrl.cancel_and_reset());
        assert!(!ctrl.is_busy());
        ctrl.shutdown();
        std::fs::remove_dir_all(staging_dir).unwrap();
        wait_for_app_updater_idle();
    }

    #[test]
    fn cancel_and_reset_resets_busy_state_and_drops_stale_events() {
        let _serial = APP_UPDATER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        wait_for_app_updater_idle();
        let mut ctrl = UpdaterController::with_config(UpdaterConfig {
            current_version: "0.0.4".into(),
            latest_json_url: String::new(),
            github_api_latest_url: String::new(),
            updates_root: None,
            install_target: InstallTargetKind::Unsupported {
                reason: iris_updater::FallbackReason::UnsupportedPlatform,
            },
            platform_target: None,
            allow_loopback_http: false,
            manifest_keys: Vec::new(),
        });
        assert!(!ctrl.cancel_and_reset());
        let t0 = Instant::now();
        assert!(ctrl.check_for_updates(true, AutoUpdateMode::Off, t0));
        let job1 = ctrl.active_job_id.expect("job 1 active");
        let delta = ctrl.apply_event(UpdaterEvent::StateChanged {
            job_id: job1,
            state: UpdaterState::Downloading {
                info: ReleaseUpdateInfo {
                    version: "0.0.5".into(),
                    tag: "v0.0.5".into(),
                    html_url: "https://example.invalid/v0.0.5".into(),
                    notes: String::new(),
                    published_at: None,
                    asset: None,
                    delta: None,
                },
                downloaded_bytes: 512,
                total_bytes: Some(1024),
                is_delta: false,
            },
        });
        assert!(delta.state_changed);
        assert!(delta.titlebar_visible_changed);

        // Turning auto-update off cancels the active job and resets to Idle immediately.
        assert!(ctrl.cancel_and_reset());
        assert_eq!(*ctrl.state(), UpdaterState::Idle);
        assert_eq!(ctrl.active_job_id, None);
        assert!(!ctrl.cancel_and_reset());

        // Any stale progress event queued before cancellation is dropped while idle.
        let stale = ctrl.apply_event(UpdaterEvent::StateChanged {
            job_id: job1,
            state: UpdaterState::Checking { manual: true },
        });
        assert!(!stale.state_changed);
        assert_eq!(*ctrl.state(), UpdaterState::Idle);

        // Wait for the cancelled singleton AppUpdater worker thread to unwind before re-checking.
        wait_for_app_updater_idle();

        // Starting Job #2 advances active_job_id; stale Job #1 UpToDate/Error buffered in `rx`
        // BEFORE draining must still be dropped instead of overwriting Job #2.
        assert!(ctrl.check_for_updates(true, AutoUpdateMode::Off, t0));
        let job2 = ctrl.active_job_id.expect("job 2 active");
        assert!(job2 > job1);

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
        assert!(matches!(spawn_err.toast, Some((_, true))));
        assert!(matches!(
            ctrl.state(),
            UpdaterState::Error {
                kind: iris_updater::UpdaterErrorKind::SpawnCheckThread,
                ..
            }
        ));
        ctrl.shutdown();
        wait_for_app_updater_idle();
    }

    #[test]
    fn buffered_job1_events_in_rx_are_dropped_after_cancel_and_job2_start() {
        let _serial = APP_UPDATER_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        wait_for_app_updater_idle();
        let mut ctrl = UpdaterController::with_config(UpdaterConfig {
            current_version: "invalid-semver".into(),
            latest_json_url: String::new(),
            github_api_latest_url: String::new(),
            updates_root: None,
            install_target: InstallTargetKind::Unsupported {
                reason: iris_updater::FallbackReason::UnsupportedPlatform,
            },
            platform_target: None,
            allow_loopback_http: false,
            manifest_keys: Vec::new(),
        });
        let mut rx = ctrl.take_receiver().expect("receiver");
        let t0 = Instant::now();

        // Job #1 runs to completion and buffers Checking + Error(InvalidCurrentVersion) in `rx`,
        // without the UI having drained `rx` yet.
        assert!(ctrl.check_for_updates(true, AutoUpdateMode::Off, t0));
        let job1 = ctrl.active_job_id.expect("job 1 active");
        wait_for_app_updater_idle();

        // User resets (e.g. AutoUpdateMode::Off) and immediately starts manual Job #2 before `rx` drains.
        assert!(!ctrl.cancel_and_reset());
        assert!(ctrl.check_for_updates(true, AutoUpdateMode::Off, t0));
        let job2 = ctrl.active_job_id.expect("job 2 active");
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
                kind: iris_updater::UpdaterErrorKind::InvalidCurrentVersion,
                manual: true,
                ..
            }
        ));

        // Disabled controller with no active job drops stray events cleanly.
        let mut disabled = UpdaterController::disabled();
        let ignored = disabled.apply_event(UpdaterEvent::StateChanged {
            job_id: 1,
            state: UpdaterState::UpToDate {
                current_version: "0.0.4".into(),
                manual: true,
            },
        });
        assert!(!ignored.state_changed);
        assert!(ignored.toast.is_none());
        assert_eq!(*disabled.state(), UpdaterState::Idle);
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
