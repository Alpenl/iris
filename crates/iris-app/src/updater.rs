//! Headless client auto-update controller (`crates/iris-app/src/updater.rs`).
//!
//! Coordinates [`iris_updater::UpdaterHandle`], periodic 12h check scheduling,
//! and pure UI state transitions without touching GPUI or windowing types.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedReceiver;
use iris_core::locale::UiLocale;
use iris_core::settings::AutoUpdateMode;
use iris_updater::{
    UpdaterConfig, UpdaterEvent, UpdaterHandle, UpdaterState, spawn_in_place_relaunch,
};

pub const AUTO_CHECK_INTERVAL: Duration = Duration::from_secs(12 * 3600);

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

pub struct UpdaterController {
    state: UpdaterState,
    handle: Option<UpdaterHandle>,
    rx: Option<UnboundedReceiver<UpdaterEvent>>,
    last_auto_check: Option<Instant>,
    locale: UiLocale,
}

impl UpdaterController {
    /// Inactive controller used in deterministic unit tests (`AppModel::from_parts`).
    pub fn disabled() -> Self {
        Self {
            state: UpdaterState::Idle,
            handle: None,
            rx: None,
            last_auto_check: None,
            locale: UiLocale::default(),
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
            handle: Some(handle),
            rx: Some(rx),
            last_auto_check: None,
            locale: UiLocale::default(),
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
        self.handle.as_ref().is_some_and(UpdaterHandle::is_busy)
    }

    /// Triggers an update check when `manual` is true or when `mode != Off` and at least
    /// [`AUTO_CHECK_INTERVAL`] has elapsed since the previous automatic check.
    pub fn check_for_updates(&mut self, manual: bool, mode: AutoUpdateMode, now: Instant) -> bool {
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
        let started = handle.start_check(manual, auto_download);
        if started && !manual {
            self.last_auto_check = Some(now);
        }
        started
    }

    /// Starts downloading & staging a previously discovered update (`Available` or retryable `Error`).
    pub fn download_available(&mut self) -> bool {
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
        handle.start_download(info)
    }

    /// Applies an incoming worker event onto `self.state` and computes minimal UI invalidations.
    pub fn apply_event(&mut self, event: UpdaterEvent) -> UpdaterTransition {
        let UpdaterEvent::StateChanged(next) = event;
        let state_changed = self.state != next;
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
            UpdaterState::Available {
                info,
                can_replace_in_place,
                ..
            } => {
                let ver = &info.version;
                let msg = if *can_replace_in_place {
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
                can_replace_in_place,
                ..
            } => {
                let ver = &info.version;
                let msg = if *can_replace_in_place {
                    match loc {
                        UiLocale::ZhHans => {
                            format!("新版本 v{ver} 已准备就绪，点击标题栏即可重启完成更新")
                        }
                        UiLocale::En => format!(
                            "Version v{ver} is ready — click the titlebar to restart and update"
                        ),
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
                message,
                manual: true,
                ..
            } => Some((message.clone(), true)),
            _ => None,
        };

        self.state = next;
        UpdaterTransition {
            titlebar_visible_changed,
            state_changed,
            toast,
        }
    }

    /// Spawns the detached OS replacement helper when `ReadyToRestart` is active.
    pub fn prepare_relaunch(&self) -> UpdateApplyAction {
        let loc = self.locale;
        let UpdaterState::ReadyToRestart {
            info,
            staged,
            can_replace_in_place,
            fallback_reason,
        } = &self.state
        else {
            return UpdateApplyAction::Unavailable(
                loc.pick("当前没有已就绪的更新包", "No staged update is ready")
                    .into(),
            );
        };
        if !can_replace_in_place {
            return UpdateApplyAction::RevealStaged {
                path: staged.payload_path.clone(),
                reason: fallback_reason.clone().unwrap_or_else(|| {
                    loc.pick(
                        "已定位下载完成的更新包，请手动完成替换",
                        "Update package revealed; please replace the app manually",
                    )
                    .into()
                }),
            };
        }
        let Some(ref handle) = self.handle else {
            return UpdateApplyAction::Unavailable(
                loc.pick("更新服务未启用", "Update service is disabled")
                    .into(),
            );
        };
        match spawn_in_place_relaunch(&handle.config().install_target, staged) {
            Ok(()) => UpdateApplyAction::SpawnedInPlace {
                version: info.version.clone(),
            },
            Err(err) => UpdateApplyAction::Unavailable(match loc {
                UiLocale::ZhHans => format!("启动原地更新失败：{err}"),
                UiLocale::En => format!("Failed to start in-place update: {err}"),
            }),
        }
    }

    pub fn shutdown(&self) {
        if let Some(ref handle) = self.handle {
            handle.shutdown();
        }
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
    use std::path::PathBuf;
    use std::time::Instant;

    use iris_core::settings::AutoUpdateMode;
    use iris_updater::{
        InstallTargetKind, ReleaseUpdateInfo, StagedUpdate, TargetAssetKind, UpdaterConfig,
        UpdaterEvent, UpdaterState,
    };

    use super::{AUTO_CHECK_INTERVAL, UpdateApplyAction, UpdaterController};

    #[test]
    fn updater_controller_transitions_schedule_throttling_and_readonly_reveal_fallback() {
        let mut ctrl = UpdaterController::with_config(UpdaterConfig {
            current_version: "0.0.4".into(),
            latest_json_url: String::new(),
            github_api_latest_url: String::new(),
            updates_root: None,
            install_target: InstallTargetKind::Unsupported {
                reason: "只读测试目录".into(),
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
        };
        let staged = StagedUpdate {
            version: "0.0.5".into(),
            tag: "v0.0.5".into(),
            html_url: info.html_url.clone(),
            kind: TargetAssetKind::MacAppZip,
            staging_dir: PathBuf::from("/tmp/iris-upd-v0.0.5"),
            payload_path: PathBuf::from("/tmp/iris-upd-v0.0.5/extracted/Iris.app"),
        };
        // Background check transitions that never appear in the titlebar must not trigger titlebar repaints.
        let hidden = ctrl.apply_event(UpdaterEvent::StateChanged(UpdaterState::Checking {
            manual: false,
        }));
        assert!(!hidden.titlebar_visible_changed);
        assert!(hidden.state_changed);

        let delta = ctrl.apply_event(UpdaterEvent::StateChanged(UpdaterState::ReadyToRestart {
            info,
            staged: staged.clone(),
            can_replace_in_place: false,
            fallback_reason: Some("只读测试目录".into()),
        }));
        assert!(delta.titlebar_visible_changed);
        assert!(delta.state_changed);
        assert!(delta.toast.is_some());

        assert_eq!(
            ctrl.prepare_relaunch(),
            UpdateApplyAction::RevealStaged {
                path: staged.payload_path,
                reason: "只读测试目录".into(),
            }
        );
    }
}
