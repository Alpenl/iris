//! GPUI window-shell bridge for client auto-update checks, background download
//! notifications, and one-click in-place replacement + restart.

use std::time::{Duration, Instant};

use gpui::Context;
use iris_app::{AUTO_CHECK_INTERVAL, UpdateApplyAction, UpdaterEvent, UpdaterState};

use super::WindowShell;
use super::state::{GeneralView, SettingsTab};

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
                            this.notify_ui(cx);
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
        if delta.titlebar_visible_changed
            || (self.overlays.palette_open && delta.state_changed)
            || (self.overlays.settings_open && delta.state_changed)
        {
            self.notify_ui(cx);
        }
    }

    pub(super) fn trigger_manual_update_check(&mut self, cx: &mut Context<Self>) {
        if self.app.check_for_updates(true, Instant::now()) {
            self.notify_ui(cx);
        } else {
            let loc = self.ui_locale();
            self.show_toast(
                loc.pick("正在执行更新任务，请稍候…", "Update task already running…"),
                cx,
            );
        }
    }

    pub(super) fn trigger_update_download(&mut self, cx: &mut Context<Self>) {
        if self.app.download_available_update() {
            let loc = self.ui_locale();
            self.show_toast(
                loc.pick(
                    "正在后台下载并校验新版本更新包…",
                    "Downloading and verifying update in background…",
                ),
                cx,
            );
            self.notify_ui(cx);
        } else {
            let fallback_url = match self.app.updater_state() {
                UpdaterState::Available { info, .. } => Some(info.html_url.clone()),
                UpdaterState::Error {
                    retry_info: Some(info),
                    ..
                } => Some(info.html_url.clone()),
                _ => None,
            };
            if let Some(url) = fallback_url {
                cx.open_url(&url);
            }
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
        self.overlays.general_view = GeneralView::Basic;
        self.open_settings_tab(Some(SettingsTab::General));
        self.notify_ui(cx);
        let entity = cx.entity().downgrade();
        cx.defer(move |cx| {
            let Some(handle) = cx
                .active_window()
                .or_else(|| cx.windows().into_iter().next())
            else {
                return;
            };
            let _ = handle.update(cx, |_, window, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.reconcile_input_focus(window, cx);
                });
            });
        });
    }
}
