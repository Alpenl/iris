//! Thin GPUI bridge translating [`iris_app::PluginBatchOutcome`] domain changes and
//! side effects into UI repaints, modal focus sync, and background timer tasks.

use std::time::{Duration, Instant};

use gpui::{ClipboardItem, Context, Window};
use iris_api::v2::Id;
use iris_app::{PluginBatchOutcome, PluginSideEffect};
use iris_core::catalog::SidebarMode;

use super::WindowShell;
use super::actions::{TakeScreenshot, ToggleFullscreen};
use super::chrome::DirectoryPopup;
use super::views::should_repaint_plugin_outcome;

impl WindowShell {
    pub(super) fn has_active_modal(&self) -> bool {
        self.has_host_consent()
            || self.overlays.settings_open
            || self.overlays.palette_open
            || self.overlays.dialog.is_some()
            || self.plugins().active_modal().is_some()
    }

    /// Single source of truth for any overlay that blocks background playback / workspace shortcuts.
    pub(super) fn has_blocking_overlay(&self) -> bool {
        self.has_active_modal()
            || self.overlays.context_menu.is_some()
            || self.overlays.popover.is_some()
            || self.app_menu_visible()
    }

    pub(super) fn sidebar_is_visible(&self) -> bool {
        if self.chrome.fullscreen {
            self.overlays.dir_popup.is_open()
        } else {
            self.settings().directory_open
        }
    }

    fn spawn_plugin_source_timeout(
        &self,
        plugin_id: String,
        request_id: Id,
        timeout: Duration,
        cx: &mut Context<Self>,
    ) -> gpui::Task<()> {
        let timer = cx.background_executor().timer(timeout);
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |this, cx| {
                let out = this.app.on_source_request_timeout(&plugin_id, request_id);
                this.apply_plugin_outcome(out, None, cx);
            });
        })
    }

    /// Drains background plugin messages (`cx.spawn_in` wakeup), auto-focusing
    /// newly opened modals and repainting only when visible UI state changed.
    pub(super) fn poll_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (outcome, _) = self.app.poll_plugins(Instant::now());
        self.apply_plugin_outcome(outcome, Some(window), cx);
    }

    /// Applies [`PluginBatchOutcome`]: dispatches platform/GPUI side effects in deterministic
    /// order, syncs modal focus & timers, and repaints the window when visible UI changed.
    pub(in crate::ui) fn apply_plugin_outcome(
        &mut self,
        outcome: PluginBatchOutcome,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let d = outcome.domain;

        let sidebar_plugins_visible =
            self.sidebar_is_visible() && self.catalog().sidebar_mode() == SidebarMode::Plugins;
        let mut dirty = should_repaint_plugin_outcome(
            outcome.dirty_slots,
            outcome.status_changed,
            &d,
            self.chrome_shown(),
            sidebar_plugins_visible,
        );

        if d.close_overlays {
            self.close_app_menu();
            self.overlays.close_all();
        }
        if self.has_host_consent() || self.plugins().active_modal().is_some() {
            self.close_app_menu();
        }
        if self.plugins().active_modal().is_none() {
            self.plugin_ui.active_slider_drag = None;
        }
        if d.stream_meta_cleared {
            self.overlays.close_variants_popover();
        }
        if d.theme_changed {
            self.sync_theme_tokens(cx);
            self.sync_viewport_effects(cx);
        }
        if d.favorites_changed {
            self.sync_favorite_scan_handle();
            self.scan_visible_favorites(cx);
        } else if d.catalog_changed {
            self.sync_favorite_scan_handle();
            self.ensure_filmstrip_thumbnails(cx);
        }

        let now = Instant::now();
        let mut workspace_dirty = d.theme_changed;
        let mut queue_dirty = false;
        for effect in outcome.effects {
            let (loading_gen, np_update) = self.app.apply_plugin_media_side_effect(&effect, now);
            if let Some(generation) = loading_gen {
                self.schedule_loading_indicator(generation, cx);
            }
            if let Some(np) = np_update {
                self.apply_now_playing_snapshot(np);
            }
            match effect {
                PluginSideEffect::ShowToast { message, is_error } => {
                    if is_error {
                        self.show_error_toast(message, cx);
                    } else {
                        self.show_toast(message, cx);
                    }
                    dirty = true;
                }
                PluginSideEffect::ShowOsd { message } => {
                    self.show_osd(message, cx);
                    dirty = true;
                }
                PluginSideEffect::FocusSidebar { open, mode } => {
                    if let Some(mode) = mode {
                        self.app.set_sidebar_mode(mode);
                    }
                    if open == Some(false) {
                        if self.chrome.fullscreen {
                            self.overlays.dir_popup = DirectoryPopup::Hidden;
                        } else if let Some(wb) =
                            self.app.workbench_mut().set_docked_directory_open(false)
                        {
                            self.apply_workbench_changes(wb, window.as_deref_mut(), cx);
                        }
                    } else if open == Some(true) || mode.is_some() {
                        if self.chrome.fullscreen {
                            self.overlays.dir_popup = DirectoryPopup::Manual;
                            self.wake_cursor(cx);
                        } else if let Some(wb) =
                            self.app.workbench_mut().set_docked_directory_open(true)
                        {
                            self.apply_workbench_changes(wb, window.as_deref_mut(), cx);
                        }
                    }
                    workspace_dirty = true;
                    dirty = true;
                }
                PluginSideEffect::CopyToClipboard { text } => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                PluginSideEffect::SetAlwaysOnTop { enabled } => {
                    if let Some(wb) = self.app.workbench_mut().set_always_on_top(enabled) {
                        self.apply_workbench_changes(wb, window.as_deref_mut(), cx);
                    }
                    workspace_dirty = true;
                    dirty = true;
                }
                PluginSideEffect::QueueRemove { index } => {
                    if self.app.remove_queue_at(index as usize).is_some() {
                        queue_dirty = true;
                        dirty = true;
                    }
                }
                PluginSideEffect::QueueClear => {
                    self.app.clear_queue();
                    queue_dirty = true;
                    dirty = true;
                }
                PluginSideEffect::QueuePlayIndex { index } => {
                    if let Some(item) = self.catalog().queue().get(index as usize).cloned() {
                        self.open_media_uri(&item.uri, Some(item.title), cx);
                        queue_dirty = true;
                        dirty = true;
                    }
                }
                PluginSideEffect::SetQueueOrder { order } => {
                    self.app.set_queue_order(order);
                    queue_dirty = true;
                    dirty = true;
                }
                PluginSideEffect::QueueAdd { items, play_next } => {
                    if play_next {
                        for item in items.into_iter().rev() {
                            let _ = self.app.insert_queue_next(item);
                        }
                    } else {
                        for item in items {
                            let _ = self.app.push_queue_item(item);
                        }
                    }
                    queue_dirty = true;
                    dirty = true;
                }
                PluginSideEffect::OpenSourceEntry {
                    plugin_id,
                    source_id,
                    entry_id,
                    variant,
                    title,
                } => {
                    self.resolve_plugin_entry(
                        &plugin_id, &source_id, &entry_id, title, variant, cx,
                    );
                    dirty = true;
                }
                PluginSideEffect::OpenSourceFolder {
                    plugin_id,
                    source_id,
                    folder_id,
                } => {
                    self.browse_plugin_source(&plugin_id, &source_id, folder_id, None, None, cx);
                    self.set_sidebar_mode(SidebarMode::Files, cx);
                    workspace_dirty = true;
                    dirty = true;
                }
                PluginSideEffect::SwitchVariant { variant_id } => {
                    self.switch_stream_variant(&variant_id, cx);
                    dirty = true;
                }
                PluginSideEffect::StepMedia { delta, wrap } => {
                    self.step(delta, wrap, cx);
                    dirty = true;
                }
                PluginSideEffect::RefreshSource {
                    plugin_id,
                    source_id,
                } => {
                    self.refresh_plugin_source(&plugin_id, &source_id, cx);
                    dirty = true;
                }
                PluginSideEffect::TakeScreenshot => {
                    if let Some(w) = window.as_deref_mut() {
                        self.take_screenshot(&TakeScreenshot, w, cx);
                        dirty = true;
                    }
                }
                PluginSideEffect::ToggleFullscreen => {
                    if let Some(w) = window.as_deref_mut() {
                        self.toggle_fullscreen(&ToggleFullscreen, w, cx);
                        dirty = true;
                    }
                }
                PluginSideEffect::OpenExternalUrl(url) => {
                    cx.open_url(&url);
                }
                PluginSideEffect::ScheduleBrowseTimeout {
                    plugin_id,
                    request_id,
                    timeout,
                } => {
                    self.plugin_ui.browse_timeout =
                        Some(self.spawn_plugin_source_timeout(plugin_id, request_id, timeout, cx));
                }
                PluginSideEffect::ScheduleResolveTimeout {
                    plugin_id,
                    request_id,
                    timeout,
                } => {
                    self.plugin_ui.resolve_timeout =
                        Some(self.spawn_plugin_source_timeout(plugin_id, request_id, timeout, cx));
                }
                PluginSideEffect::MediaResolveStarted => {
                    self.catalog_ui.remote_load = None;
                    dirty = true;
                }
                PluginSideEffect::MediaLoadCancelled => {
                    self.plugin_ui.resolve_timeout = None;
                    dirty = true;
                }
                PluginSideEffect::MediaOpenSucceeded => {
                    self.plugin_ui.resolve_timeout = None;
                    self.catalog_ui.remote_load = None;
                    self.overlays.close_menus();
                    self.active_mut().image.reset();
                    self.on_media_opened_ui(cx);
                    dirty = true;
                }
                PluginSideEffect::MediaOpenFailed { .. } => {
                    self.plugin_ui.resolve_timeout = None;
                    self.catalog_ui.remote_load = None;
                    self.overlays.close_menus();
                    self.active_mut().image.reset();
                    self.sync_viewport_effects(cx);
                    dirty = true;
                }
                PluginSideEffect::PlaybackStopped => {
                    self.active_mut().image.reset();
                    self.sleep_preventer
                        .set_active(self.app.playback().should_prevent_sleep());
                    self.sync_now_playing(true);
                    dirty = true;
                }
                PluginSideEffect::ScheduleOverlayWake { delay } => {
                    if self.plugin_ui.overlay_wake.is_none() {
                        let timer = cx.background_executor().timer(delay);
                        self.plugin_ui.overlay_wake = Some(cx.spawn(async move |this, cx| {
                            timer.await;
                            let _ = this.update(cx, |this, cx| {
                                this.plugin_ui.overlay_wake = None;
                                this.step_timed_overlay_frame(cx);
                            });
                        }));
                    }
                }
                PluginSideEffect::ClearOverlayWake => {
                    self.plugin_ui.overlay_wake = None;
                }
                PluginSideEffect::ClearOwnerGlyphs(owner) => {
                    self.plugin_ui.glyphs.clear_owner(&owner);
                }
                PluginSideEffect::ClearAllGlyphs => {
                    self.plugin_ui.glyphs.clear();
                }
                PluginSideEffect::ResetThumbnails => {
                    self.plugin_ui.thumbnails.reset();
                }
            }
        }
        if workspace_dirty {
            let ws_out = self.app.broadcast_plugin_workspace_changed(now);
            if ws_out.status_changed
                || ws_out.dirty_slots != Default::default()
                || ws_out.domain != Default::default()
                || !ws_out.effects.is_empty()
            {
                self.apply_plugin_outcome(ws_out, window.as_deref_mut(), cx);
            }
        }
        if queue_dirty {
            let q_out = self.app.broadcast_plugin_queue_changed(now);
            if q_out.status_changed
                || q_out.dirty_slots != Default::default()
                || q_out.domain != Default::default()
                || !q_out.effects.is_empty()
            {
                self.apply_plugin_outcome(q_out, window.as_deref_mut(), cx);
            }
        }

        let needs_modal_sync = self.plugins().modal().focus_pending() || d.consent_changed;
        let needs_focus_reconcile = d.consent_changed || d.modal_changed || d.close_overlays;
        if let Some(window) = window {
            self.chrome.pending_focus_reconcile = false;
            if needs_modal_sync {
                self.sync_plugin_modal_focus(window);
            }
            if needs_focus_reconcile {
                self.reconcile_input_focus(window, cx);
            }
        } else if needs_modal_sync || needs_focus_reconcile {
            self.chrome.pending_focus_reconcile = true;
            dirty = true;
        }
        if (d.modal_changed || d.consent_changed || d.close_overlays)
            && !self.has_blocking_overlay()
            && self.auto_hide_chrome_active()
        {
            self.wake_cursor(cx);
        }
        self.sync_view_timer(cx);
        if dirty {
            self.notify_ui(cx);
        }
    }

    pub(super) fn sync_plugin_modal_focus(&mut self, window: &mut Window) {
        if self.has_host_consent() {
            self.close_app_menu();
            self.text_inputs.active_form_key = None;
            if !self.focus.is_focused(window) {
                self.focus.focus(window);
            }
            return;
        }
        if !self.app.take_plugin_modal_focus_pending() {
            return;
        }
        if self.app.plugins().active_modal().is_some() {
            self.close_app_menu();
            self.overlays.close_all();
        }
        let modal = self.app.plugins().active_modal();
        let focus_input = self.text_inputs.sync_plugin_modal(modal);
        let current_modal_input = modal.is_some()
            && self
                .text_inputs
                .active_form_key
                .as_deref()
                .is_some_and(|key| key.starts_with("modal:"))
            && self.text_inputs.form_focus.is_focused(window);
        if focus_input {
            self.text_inputs.form_focus.focus(window);
        } else if !current_modal_input {
            self.focus.focus(window);
        }
    }

    /// Sends `ModalSubmit` while keeping the modal open and preserving user-entered
    /// `modal:*` fields until the plugin validates and replies `CloseModal`.
    pub(super) fn submit_active_plugin_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text_inputs = &self.text_inputs;
        let out = self.app.submit_active_plugin_modal(
            |pid, modal| text_inputs.collect_modal_values(pid, modal),
            Instant::now(),
        );
        self.apply_plugin_outcome(out, Some(window), cx);
    }

    /// Unconditionally dismisses the active plugin modal (`Esc` / Cancel / scrim click),
    /// clears `modal:*` fields, and notifies the plugin via `ModalCancel`.
    pub(super) fn cancel_active_plugin_modal(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let Some(out) = self.app.cancel_active_plugin_modal(Instant::now()) else {
            return;
        };
        self.plugin_ui.active_slider_drag = None;
        self.text_inputs.clear_modal_fields();
        self.apply_plugin_outcome(out, window, cx);
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }

    pub(super) fn invoke_plugin_command(
        &mut self,
        plugin_id: &str,
        command_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self
            .app
            .invoke_plugin_command(plugin_id, command_id, Instant::now());
        self.apply_plugin_outcome(out, Some(window), cx);
    }

    pub(super) fn invoke_plugin_widget_action(
        &mut self,
        plugin_id: &str,
        action_id: &str,
        value: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self
            .app
            .invoke_plugin_widget_action(plugin_id, action_id, value, Instant::now());
        self.apply_plugin_outcome(out, Some(window), cx);
    }

    pub(super) fn invoke_plugin_action(
        &mut self,
        plugin_id: &str,
        action_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.invoke_plugin_widget_action(plugin_id, action_id, None, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn invoke_plugin_source_entry_action(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        folder_id: Option<String>,
        entry_id: &str,
        action_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.invoke_plugin_source_entry_action(
            plugin_id,
            source_id,
            folder_id,
            entry_id,
            action_id,
            Instant::now(),
        );
        self.apply_plugin_outcome(out, Some(window), cx);
    }

    pub(super) fn toggle_plugin_enabled(
        &mut self,
        id: &str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if !enabled {
            self.text_inputs.clear_plugin_sidebar_fields(id);
        }
        let (out, wb) = self.app.toggle_plugin_enabled(id, enabled, Instant::now());
        self.apply_plugin_outcome(out, None, cx);
        self.apply_workbench_changes(wb, None, cx);
        self.notify_ui(cx);
    }

    pub(super) fn uninstall_plugin(&mut self, id: &str, keep_data: bool, cx: &mut Context<Self>) {
        let (rejected, out, wb) = self.app.uninstall_plugin(id, keep_data, Instant::now());
        if rejected {
            self.apply_plugin_outcome(out, None, cx);
            return;
        }
        self.text_inputs.clear_plugin_sidebar_fields(id);
        if self.overlays.plugin_detail.as_deref() == Some(id) {
            self.overlays.plugin_detail = None;
        }
        self.apply_plugin_outcome(out, None, cx);
        self.apply_workbench_changes(wb, None, cx);
        self.notify_ui(cx);
    }

    pub(super) fn reload_plugins(&mut self, cx: &mut Context<Self>) {
        let (enabled_ids, out) = self.app.reload_plugins(Instant::now());
        self.apply_plugin_outcome(out, None, cx);
        self.text_inputs
            .retain_enabled_sidebar_fields(|pid| enabled_ids.iter().any(|id| id == pid));
        let detail_missing = self
            .overlays
            .plugin_detail
            .as_deref()
            .is_some_and(|id| !self.app.plugins().list().iter().any(|info| info.id == id));
        if detail_missing {
            self.overlays.plugin_detail = None;
            self.overlays.reset_settings_scroll();
        }
        self.sync_viewport_effects(cx);
        self.notify_ui(cx);
    }

    pub(super) fn trigger_github_plugin_update_check(
        &mut self,
        only_plugin: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let (started, count) =
            self.app
                .check_github_plugin_updates(true, only_plugin, Instant::now());
        if started {
            if only_plugin.is_some() {
                self.show_toast(
                    loc.pick("正在检查插件更新…", "Checking plugin updates…"),
                    cx,
                );
            } else {
                self.show_toast(
                    loc.pick(
                        "正在后台检查全部 GitHub 插件更新…",
                        "Checking updates for all GitHub plugins…",
                    ),
                    cx,
                );
            }
            self.notify_ui(cx);
        } else if count == 0 {
            self.show_toast(
                loc.pick(
                    "当前没有可检查更新的未锁定 GitHub 插件",
                    "No unpinned GitHub plugins eligible for update checks",
                ),
                cx,
            );
        } else {
            self.show_toast(
                loc.pick(
                    "插件更新检查正在进行中，请稍候…",
                    "Plugin update check already in progress…",
                ),
                cx,
            );
        }
    }

    pub(super) fn set_plugin_github_policy(
        &mut self,
        plugin_id: &str,
        auto_update: bool,
        unpin: bool,
        cx: &mut Context<Self>,
    ) {
        let out = self
            .app
            .set_plugin_github_policy(plugin_id, auto_update, unpin);
        self.apply_plugin_outcome(out, None, cx);
        self.notify_ui(cx);
        if unpin {
            let loc = self.ui_locale();
            self.show_toast(
                loc.pick(
                    "已解除版本锁定并开启自动更新",
                    "Version unpinned and auto-update enabled",
                ),
                cx,
            );
        }
    }

    pub(super) fn open_plugin_github_review(
        &mut self,
        plugin_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.open_plugin_github_review(plugin_id);
        self.apply_plugin_outcome(out, Some(window), cx);
        self.notify_ui(cx);
    }
}
