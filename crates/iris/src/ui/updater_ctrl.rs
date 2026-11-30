//! GPUI window-shell bridge for client auto-update checks, background download
//! notifications, and one-click in-place replacement + restart.

use std::time::{Duration, Instant};

use gpui::Context;
use iris_app::{AUTO_CHECK_INTERVAL, UpdateApplyAction};
use iris_core::updater::{UpdaterEvent, UpdaterState};

use super::WindowShell;
use super::state::SettingsTab;
use super::views::DirtyRegions;

const STARTUP_UPDATE_CHECK_DELAY: Duration = Duration::from_secs(3);

impl WindowShell {
    pub(super) fn start_updater_schedule(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(STARTUP_UPDATE_CHECK_DELAY)
                .await;
            loop {
                let alive = this
                    .update(cx, |this, cx| {
                        let now = Instant::now();
                        let _ = this.app.check_for_updates(false, now);
                        let (started_plg, _) =
                            this.app.check_github_plugin_updates(false, None, now);
                        if started_plg && this.overlays.settings_open {
                            this.notify_regions(DirtyRegions::settings_only(), cx);
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
                cx.background_executor().timer(AUTO_CHECK_INTERVAL).await;
            }
        })
        .detach();
    }

    pub(super) fn on_updater_event(&mut self, event: UpdaterEvent, cx: &mut Context<Self>) {
        let delta = self.app.on_updater_event(event);
        if let Some((msg, is_error)) = delta.toast {
            if is_error {
                self.show_error_toast(msg, cx);
            } else {
                self.show_toast(msg, cx);
            }
        }
        let regions = DirtyRegions {
            root: delta.titlebar_changed || self.overlays.palette_open,
            settings: self.overlays.settings_open && delta.settings_changed,
            ..DirtyRegions::NONE
        };
        if regions.any() {
            self.notify_regions(regions, cx);
        }
    }

    pub(super) fn trigger_manual_update_check(&mut self, cx: &mut Context<Self>) {
        if self.app.check_for_updates(true, Instant::now()) {
            self.notify_regions(
                DirtyRegions {
                    root: true,
                    settings: self.overlays.settings_open,
                    ..DirtyRegions::NONE
                },
                cx,
            );
        } else {
            self.show_toast("正在执行更新任务，请稍候…", cx);
        }
    }

    pub(super) fn trigger_update_download(&mut self, cx: &mut Context<Self>) {
        if self.app.download_available_update() {
            self.show_toast("正在后台下载并校验新版本更新包…", cx);
            self.notify_regions(
                DirtyRegions {
                    root: true,
                    settings: self.overlays.settings_open,
                    ..DirtyRegions::NONE
                },
                cx,
            );
        } else if let UpdaterState::Available { info, .. } = self.app.updater_state() {
            let url = info.html_url.clone();
            cx.open_url(&url);
        }
    }

    pub(super) fn apply_ready_update_and_restart(&mut self, cx: &mut Context<Self>) {
        match self.app.prepare_update_relaunch() {
            UpdateApplyAction::SpawnedInPlace { .. } => {
                self.shutdown();
                cx.quit();
            }
            UpdateApplyAction::RevealStaged { path, reason } => {
                cx.reveal_path(&path);
                self.show_toast(reason, cx);
            }
            UpdateApplyAction::Unavailable(msg) => {
                self.show_error_toast(msg, cx);
            }
        }
    }

    pub(super) fn open_update_settings(&mut self, cx: &mut Context<Self>) {
        self.overlays.open_settings(Some(SettingsTab::Appearance));
        self.notify_regions(
            DirtyRegions {
                root: true,
                settings: true,
                dock: true,
                ..DirtyRegions::NONE
            },
            cx,
        );
    }
}
