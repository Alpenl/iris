//! GPUI window-shell bridge for client auto-update checks, background download
//! notifications, and one-click in-place replacement + restart.
//!
//! All network checks/downloads run on the single app-level `UpdaterController` owned
//! by [`super::window_manager::WindowManager`], which mirrors `UpdaterState` to every
//! open window so multiple windows never collide on `ThreadRole::AppUpdater` (cap = 1).

use gpui::Context;
use iris_app::UpdaterState;

use super::WindowShell;
use super::state::{GeneralView, SettingsTab};
use super::window_manager::WindowManager;

impl WindowShell {
    pub(super) fn on_mirrored_updater_state(
        &mut self,
        next: UpdaterState,
        toast: Option<(String, bool)>,
        cx: &mut Context<Self>,
    ) {
        let delta = self.app.mirror_updater_state(next);
        if let Some((msg, is_error)) = toast {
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
        let wid = self.window_id;
        cx.defer(move |cx| WindowManager::trigger_manual_update_check(wid, cx));
    }

    pub(super) fn trigger_update_download(&mut self, cx: &mut Context<Self>) {
        let wid = self.window_id;
        cx.defer(move |cx| WindowManager::trigger_update_download(wid, cx));
    }

    pub(super) fn apply_ready_update_and_restart(&mut self, cx: &mut Context<Self>) {
        let wid = self.window_id;
        cx.defer(move |cx| WindowManager::apply_ready_update_and_restart(wid, cx));
    }

    pub(super) fn open_update_settings(&mut self, cx: &mut Context<Self>) {
        self.overlays.general_view = GeneralView::Basic;
        self.open_settings_tab(Some(SettingsTab::General));
        self.notify_ui(cx);
        let handle = self.window_handle;
        let entity = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                let _ = entity.update(cx, |this, cx| {
                    this.reconcile_input_focus(window, cx);
                });
            });
        });
    }
}
