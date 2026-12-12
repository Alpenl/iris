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
use super::state::{BrowsePage, InlinePluginForm};
use super::views::should_repaint_plugin_outcome;
use super::window_manager::{PluginLifecycleBroadcast, WindowManager};

fn sidebar_slider_drag_owner(scope: &str) -> Option<&str> {
    let rest = scope.strip_prefix("sb:")?;
    let (len_str, after_len) = rest.split_once(':')?;
    let pid_len: usize = len_str.parse().ok()?;
    let pid = after_len.get(..pid_len)?;
    after_len
        .as_bytes()
        .get(pid_len)
        .is_some_and(|&b| b == b':')
        .then_some(pid)
}

fn should_clear_slider_drag(
    active_drag: Option<&str>,
    close_overlays: bool,
    has_host_consent: bool,
    has_active_plugin_modal: bool,
    has_sidebar_panel_for_owner: impl FnOnce(&str) -> bool,
) -> bool {
    let Some(scope) = active_drag else {
        return false;
    };
    if close_overlays || has_host_consent {
        return true;
    }
    if scope.starts_with("md:") {
        return !has_active_plugin_modal;
    }
    if scope.starts_with("sb:") {
        if has_active_plugin_modal {
            return true;
        }
        return !sidebar_slider_drag_owner(scope).is_some_and(has_sidebar_panel_for_owner);
    }
    true
}

impl WindowShell {
    pub(in crate::ui) fn is_inline_form_expecting(&self, pid: &str) -> bool {
        self.catalog_ui
            .inline_form
            .as_ref()
            .is_some_and(|f| f.plugin_id == pid)
    }

    /// True when the active plugin modal is hosted inline inside the 浏览 sidebar
    /// instead of a floating center modal dialog.
    pub(in crate::ui) fn is_active_plugin_modal_inline(&self) -> bool {
        !self.has_host_consent()
            && self.sidebar_is_visible()
            && self.app.sidebar_mode() == SidebarMode::Browse
            && self
                .plugins()
                .active_modal()
                .is_some_and(|(pid, _)| self.is_inline_form_expecting(pid))
    }

    /// True when a plugin modal is open as a floating center dialog rather than hosted
    /// inline inside the Browse sidebar.
    pub(in crate::ui) fn has_floating_plugin_modal(&self) -> bool {
        self.plugins().active_modal().is_some() && !self.is_active_plugin_modal_inline()
    }

    /// Cancels an active (or still-loading) inline sidebar plugin form without ever
    /// disturbing a floating center plugin modal.
    pub(in crate::ui) fn cancel_inline_plugin_form(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if !self.has_floating_plugin_modal()
            && (self.is_active_plugin_modal_inline() || self.catalog_ui.inline_form.is_some())
        {
            self.cancel_active_plugin_modal(window, cx);
        }
    }

    pub(super) fn has_active_modal(&self) -> bool {
        self.has_host_consent()
            || self.overlays.settings_open
            || self.overlays.palette_open
            || self.overlays.dialog.is_some()
            || self.has_floating_plugin_modal()
    }

    /// Single source of truth for any overlay that blocks background playback / workspace shortcuts.
    pub(super) fn has_blocking_overlay(&self) -> bool {
        self.has_active_modal()
            || self.overlays.context_menu.is_some()
            || self.overlays.popover.is_some()
            || self.app_menu_visible()
    }

    pub(super) fn sidebar_is_visible(&self) -> bool {
        if self.sidebar_floats() {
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
        self.try_dispatch_pending_launch_action(Some(window), cx);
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

        let sidebar_plugins_visible = self.visible_plugin_panel().is_some();
        let mut dirty = should_repaint_plugin_outcome(
            outcome.dirty_slots,
            outcome.status_changed,
            &d,
            self.chrome_shown(),
            sidebar_plugins_visible,
        );

        if d.close_overlays {
            if self.catalog_ui.inline_form.is_some() {
                self.overlays.close_menus();
                self.overlays.close_settings();
                self.overlays.palette_open = false;
                self.overlays.dialog = None;
                self.overlays.dialog_error = None;
                self.overlays.pending_confirm = None;
            } else {
                self.overlays.close_all();
            }
        }
        if d.modal_changed
            && self.plugins().active_modal().is_none()
            && self.catalog_ui.inline_form.is_some()
        {
            self.catalog_ui.inline_form = None;
            if self.catalog_ui.browse_page == BrowsePage::InlineForm {
                self.catalog_ui.browse_page = if self.catalog().active_source().is_local() {
                    BrowsePage::Home
                } else {
                    BrowsePage::Location
                };
                self.catalog_ui.browse_page_gen = self.catalog().dir_generation();
            }
            dirty = true;
        }
        if self.has_host_consent() || self.plugins().active_modal().is_some() {
            self.overlays.close_app_menu();
        }
        let clear_slider_drag = should_clear_slider_drag(
            self.plugin_ui.active_slider_drag.as_deref(),
            d.close_overlays,
            self.has_host_consent(),
            self.plugins().active_modal().is_some(),
            |owner| {
                self.plugins().is_ready(owner)
                    && self
                        .plugins()
                        .sidebar_panels()
                        .iter()
                        .any(|(pid, _)| *pid == owner)
            },
        );
        if clear_slider_drag {
            self.plugin_ui.active_slider_drag = None;
        }
        if d.stream_meta_cleared {
            self.overlays.close_variants_popover();
        }
        if d.theme_changed {
            self.sync_theme_tokens(cx);
            self.reconcile_app_menu();
            self.sync_viewport_effects(cx);
        }
        if d.favorites_changed {
            self.sync_favorite_scan_handle();
            self.scan_visible_favorites(cx);
        } else if d.catalog_changed {
            self.sync_favorite_scan_handle();
            self.ensure_filmstrip_thumbnails(cx);
        }
        if d.catalog_changed && self.catalog_ui.sidebar_kb_active {
            self.sync_sidebar_kb_cursor();
        }

        let now = Instant::now();
        let mut workspace_dirty = d.theme_changed;
        let mut queue_dirty = false;
        let mut state_dirty = false;
        for effect in outcome.effects {
            let (loading_gen, np_update) = self.app.apply_plugin_media_side_effect(&effect, now);
            if let Some(generation) = loading_gen {
                self.schedule_loading_indicator(generation, cx);
            }
            if let Some(np) = np_update {
                self.apply_now_playing_snapshot(np, cx);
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
                        self.catalog_ui.source_tab_dropdown_open = false;
                        if self.sidebar_floats() {
                            self.overlays.dir_popup = DirectoryPopup::Hidden;
                        } else if let Some(wb) =
                            self.app.workbench_mut().set_docked_directory_open(false)
                        {
                            self.apply_workbench_changes(wb, window.as_deref_mut(), cx);
                        }
                    } else if open == Some(true) || mode.is_some() {
                        if mode.is_none() && !self.sidebar_is_visible() {
                            self.app.apply_default_sidebar_mode_on_open();
                        }
                        if self.sidebar_floats() {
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
                    let wb = self.app.set_queue_order(order);
                    self.apply_workbench_changes(wb, window.as_deref_mut(), cx);
                    queue_dirty = true;
                    state_dirty = true;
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
                    self.set_sidebar_mode(SidebarMode::Browse, cx);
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
                    self.sleep_preventer
                        .set_active(self.app.playback().should_prevent_sleep());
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
                    self.video_preview.clear_hover();
                    self.on_media_open_failed_ui(cx);
                    dirty = true;
                }
                PluginSideEffect::PlaybackStopped => {
                    self.video_preview.clear_hover();
                    self.active_mut().image.reset();
                    self.sleep_preventer
                        .set_active(self.app.playback().should_prevent_sleep());
                    self.sync_now_playing(true, cx);
                    cx.defer(WindowManager::maybe_flush_deferred_github_updates);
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
                    self.plugin_ui.inline_svgs.evict_owner(&owner);
                }
                PluginSideEffect::ClearAllGlyphs => {
                    self.plugin_ui.glyphs.clear();
                }
                PluginSideEffect::ResetThumbnails => {
                    self.plugin_ui.thumbnails.reset();
                }
                PluginSideEffect::ActivatePluginPreset { plugin_id, active } => {
                    let win_size = self.current_window_size_for_preset(window.as_deref());
                    if let Some(switch_out) = self
                        .app
                        .apply_plugin_preset_request(&plugin_id, active, win_size, now)
                    {
                        let loc = self.ui_locale();
                        let name = self
                            .app
                            .find_preset(&switch_out.active_preset_id)
                            .map(|p| super::strings::presets::preset_display_name(loc, &p))
                            .unwrap_or_else(|| switch_out.active_preset_name.clone());
                        self.apply_preset_switch_outcome(
                            switch_out,
                            window.as_deref_mut(),
                            cx,
                            Some(super::strings::presets::switched_toast(loc, &name)),
                        );
                        dirty = true;
                    }
                }
            }
        }
        if outcome.dirty_slots.preset
            || outcome.status_changed
            || d.uninstalled_changed
            || d.presets_changed
        {
            self.reconcile_plugin_presets(window.as_deref_mut(), cx);
        }
        if outcome.status_changed
            || outcome.dirty_slots.sidebar
            || outcome.dirty_slots.modal
            || d.modal_changed
        {
            self.prune_inline_svgs();
        }
        if workspace_dirty {
            self.broadcast_workspace_changed_now(window.as_deref_mut(), cx);
        }
        if queue_dirty {
            self.broadcast_queue_changed_now(window.as_deref_mut(), cx);
            if let Some(warning) = self.queue_save_warning() {
                self.show_error_toast(warning, cx);
            }
        }
        if state_dirty {
            let state_out = self.app.broadcast_plugin_state_changed(now);
            if state_out.status_changed
                || state_out.dirty_slots != Default::default()
                || state_out.domain != Default::default()
                || !state_out.effects.is_empty()
            {
                self.apply_plugin_outcome(state_out, window.as_deref_mut(), cx);
            }
        }

        let needs_modal_sync = self.plugins().modal().focus_pending() || d.consent_changed;
        // A deferred modal dismissal may be consumed by a later, unrelated poll.
        let needs_focus_reconcile = needs_modal_sync || d.modal_changed || d.close_overlays;
        if let Some(window) = window {
            self.chrome.pending_focus_reconcile = false;
            if needs_modal_sync {
                self.sync_plugin_modal_focus(window);
            }
            if needs_focus_reconcile {
                self.reconcile_input_focus(window, cx);
            }
        } else if needs_focus_reconcile {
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

    pub(in crate::ui) fn broadcast_workspace_changed_now(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.broadcast_plugin_workspace_changed(Instant::now());
        if out.status_changed
            || out.dirty_slots != Default::default()
            || out.domain != Default::default()
            || !out.effects.is_empty()
        {
            self.apply_plugin_outcome(out, window, cx);
        }
    }

    pub(in crate::ui) fn broadcast_queue_changed_now(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let out = self.app.broadcast_plugin_queue_changed(Instant::now());
        if out.status_changed
            || out.dirty_slots != Default::default()
            || out.domain != Default::default()
            || !out.effects.is_empty()
        {
            self.apply_plugin_outcome(out, window, cx);
        }
    }

    pub(super) fn sync_plugin_modal_focus(&mut self, window: &mut Window) {
        if self.has_host_consent() {
            self.overlays.close_app_menu();
            self.text_inputs.active_form_key = None;
            if !self.focus.is_focused(window) {
                self.focus.focus(window);
            }
            return;
        }
        if !self.app.take_plugin_modal_focus_pending() {
            return;
        }
        if let Some((pid, modal)) = self.app.plugins().active_modal() {
            let pid = pid.to_owned();
            let modal_id = modal.id.clone();
            if self.is_inline_form_expecting(&pid) {
                self.overlays.close_menus();
                self.overlays.close_settings();
                self.overlays.palette_open = false;
                self.overlays.dialog = None;
                self.overlays.dialog_error = None;
                self.overlays.pending_confirm = None;
                self.app.set_sidebar_mode(SidebarMode::Browse);
                self.catalog_ui.browse_page = BrowsePage::InlineForm;
                self.catalog_ui.browse_page_gen = self.catalog().dir_generation();
                let focus_field = self
                    .catalog_ui
                    .inline_form
                    .as_mut()
                    .and_then(|f| f.focus_field.take());
                let modal_ref = self.app.plugins().active_modal();
                let mut focus_input = self.text_inputs.sync_plugin_modal(modal_ref);
                if let Some(field_id) = focus_field {
                    let visible = self.app.plugins().active_modal().is_some_and(|(p, md)| {
                        let auth_val = super::plugin_ui::webdav_modal_auth_value(
                            p,
                            md,
                            &self.text_inputs.form_fields,
                        );
                        super::plugin_ui::is_webdav_field_visible(p, &md.id, &field_id, &auth_val)
                    });
                    let target_key = format!("modal:{pid}:{modal_id}:{field_id}");
                    if visible && self.text_inputs.form_fields.contains_key(&target_key) {
                        self.text_inputs.active_form_key = Some(target_key);
                        focus_input = true;
                    }
                }
                let current_modal_input = self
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
                return;
            }
            self.overlays.close_all();
        }
        let modal = self.app.plugins().active_modal();
        let focus_input = self.text_inputs.sync_plugin_modal(modal);
        // Plugin readiness invalidates every slot, including an empty modal.
        // Clear stale modal fields above, but leave other inputs focused.
        // reconcile_input_focus restores the viewport for a dismissed form.
        if modal.is_none() {
            return;
        }
        let current_modal_input = self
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

    /// Sends `ModalSubmit` with optional synthetic fields (e.g. `_probe = "test" | "save"`),
    /// keeping the modal open and preserving user-entered `modal:*` fields until the plugin replies.
    pub(super) fn submit_active_plugin_modal_with_extra(
        &mut self,
        extra: &[(&str, &str)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text_inputs = &self.text_inputs;
        let out = self.app.submit_active_plugin_modal(
            |pid, modal| {
                let mut values = text_inputs.collect_modal_values(pid, modal);
                for &(k, v) in extra {
                    values.insert(k.to_owned(), v.to_owned());
                }
                values
            },
            Instant::now(),
        );
        self.apply_plugin_outcome(out, Some(window), cx);
    }

    /// Sends `ModalSubmit` while keeping the modal open and preserving user-entered
    /// `modal:*` fields until the plugin validates and replies `CloseModal`.
    pub(super) fn submit_active_plugin_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_webdav_form = self.plugins().active_modal().is_some_and(|(pid, modal)| {
            pid == "iris.webdav" && matches!(modal.id.as_str(), "webdav.add" | "webdav.edit")
        });
        if is_webdav_form {
            self.submit_active_plugin_modal_with_extra(&[("_probe", "save")], window, cx);
        } else {
            self.submit_active_plugin_modal_with_extra(&[], window, cx);
        }
    }

    /// Opens a plugin's add-location command as an inline 浏览 sidebar form.
    pub(in crate::ui) fn open_inline_source_add(
        &mut self,
        plugin_id: &str,
        command_id: &str,
        add_label: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.plugins().active_modal().is_some() {
            self.cancel_active_plugin_modal(Some(window), cx);
        }
        self.catalog_ui.inline_form = Some(InlinePluginForm {
            plugin_id: plugin_id.to_owned(),
            editing_source: None,
            add_label: add_label.into(),
            focus_field: None,
        });
        self.show_browse_page(BrowsePage::InlineForm, cx);
        self.invoke_plugin_command(plugin_id, command_id, window, cx);
    }

    /// Opens a plugin location's Configure form inline inside the 浏览 sidebar,
    /// optionally focusing a specific field (such as `"secret"` from `更新密码`).
    pub(in crate::ui) fn open_inline_source_edit(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        source_name: &str,
        focus_field: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.plugins().active_modal().is_some() {
            self.cancel_active_plugin_modal(Some(window), cx);
        }
        self.catalog_ui.inline_form = Some(InlinePluginForm {
            plugin_id: plugin_id.to_owned(),
            editing_source: Some((source_id.to_owned(), source_name.to_owned())),
            add_label: source_name.to_owned(),
            focus_field: focus_field.map(str::to_owned),
        });
        self.show_browse_page(BrowsePage::InlineForm, cx);
        self.manage_plugin_source(
            plugin_id,
            source_id,
            iris_api::SourceManageAction::Configure,
            window,
            cx,
        );
    }

    /// Unconditionally dismisses the active plugin modal (`Esc` / Cancel / scrim click),
    /// clears `modal:*` fields, and notifies the plugin via `ModalCancel`.
    pub(super) fn cancel_active_plugin_modal(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let inline = self.catalog_ui.inline_form.take();
        if inline.is_some() && self.catalog_ui.browse_page == BrowsePage::InlineForm {
            let return_to_location = inline
                .as_ref()
                .and_then(|f| f.editing_source.as_ref())
                .is_some_and(|(sid, _)| {
                    matches!(
                        self.catalog().active_source(),
                        iris_app::ActiveSource::Plugin(ps) if ps.source_id == *sid
                    )
                });
            self.catalog_ui.browse_page = if return_to_location {
                BrowsePage::Location
            } else {
                BrowsePage::Home
            };
            self.catalog_ui.browse_page_gen = self.catalog().dir_generation();
        }
        let Some(out) = self.app.cancel_active_plugin_modal(Instant::now()) else {
            if inline.is_some() {
                self.notify_ui(cx);
            }
            return;
        };
        if self
            .plugin_ui
            .active_slider_drag
            .as_deref()
            .is_some_and(|s| s.starts_with("md:"))
        {
            self.plugin_ui.active_slider_drag = None;
        }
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

    pub(super) fn clear_plugin_sidebar_runtime(&mut self, id: &str) {
        self.text_inputs.clear_plugin_sidebar_fields(id);
        self.plugin_ui.inline_svgs.evict_owner(id);
        if self
            .catalog_ui
            .inline_form
            .as_ref()
            .is_some_and(|f| f.plugin_id == id)
        {
            self.catalog_ui.inline_form = None;
            if self.catalog_ui.browse_page == BrowsePage::InlineForm {
                self.catalog_ui.browse_page = BrowsePage::Home;
                self.catalog_ui.browse_page_gen = self.catalog().dir_generation();
            }
        }
        if self
            .plugin_ui
            .active_slider_drag
            .as_deref()
            .and_then(sidebar_slider_drag_owner)
            == Some(id)
        {
            self.plugin_ui.active_slider_drag = None;
        }
    }

    pub(super) fn toggle_plugin_enabled(
        &mut self,
        id: &str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if !enabled {
            self.clear_plugin_sidebar_runtime(id);
        }
        let (out, wb) = self.app.toggle_plugin_enabled(id, enabled, Instant::now());
        self.apply_plugin_outcome(out, None, cx);
        self.apply_workbench_changes(wb, None, cx);
        self.reconcile_plugin_presets(None, cx);
        if !enabled {
            let wid = self.window_id;
            let pid = id.to_owned();
            cx.defer(move |cx| {
                WindowManager::broadcast_plugin_lifecycle(
                    wid,
                    PluginLifecycleBroadcast::Disabled(pid),
                    cx,
                );
            });
        }
        self.notify_ui(cx);
    }

    pub(super) fn uninstall_plugin(&mut self, id: &str, keep_data: bool, cx: &mut Context<Self>) {
        let (rejected, out, wb) = self.app.uninstall_plugin(id, keep_data, Instant::now());
        if rejected {
            self.apply_plugin_outcome(out, None, cx);
            return;
        }
        self.clear_plugin_sidebar_runtime(id);
        if self.overlays.plugin_detail.as_deref() == Some(id) {
            self.overlays.plugin_detail = None;
        }
        self.apply_plugin_outcome(out, None, cx);
        self.apply_workbench_changes(wb, None, cx);
        self.reconcile_plugin_presets(None, cx);
        let wid = self.window_id;
        let pid = id.to_owned();
        cx.defer(move |cx| {
            WindowManager::broadcast_plugin_lifecycle(
                wid,
                PluginLifecycleBroadcast::Uninstalled(pid),
                cx,
            );
        });
        self.notify_ui(cx);
    }

    pub(super) fn reload_plugins(&mut self, cx: &mut Context<Self>) {
        let (enabled_ids, out) = self.app.reload_plugins(Instant::now());
        self.plugin_ui.active_slider_drag = None;
        self.plugin_ui.inline_svgs.clear_all();
        self.apply_plugin_outcome(out, None, cx);
        self.reconcile_plugin_presets(None, cx);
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
        let wid = self.window_id;
        cx.defer(move |cx| {
            WindowManager::broadcast_plugin_lifecycle(
                wid,
                PluginLifecycleBroadcast::Reloaded(enabled_ids),
                cx,
            );
        });
        self.sync_viewport_effects(cx);
        self.notify_ui(cx);
    }

    /// Cleans up window-local plugin UI state (active slider drag, sidebar form buffers,
    /// plugin detail page, per-window SVG cache, and theme/preset fallbacks) when a sibling
    /// window disables, uninstalls, reloads, or resets plugins.
    pub(super) fn on_peer_plugin_lifecycle(
        &mut self,
        event: &PluginLifecycleBroadcast,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PluginLifecycleBroadcast::Disabled(pid) => {
                self.clear_plugin_sidebar_runtime(pid);
            }
            PluginLifecycleBroadcast::Uninstalled(pid) => {
                self.clear_plugin_sidebar_runtime(pid);
                if self.overlays.plugin_detail.as_deref() == Some(pid.as_str()) {
                    self.overlays.plugin_detail = None;
                    self.overlays.reset_settings_scroll();
                }
            }
            PluginLifecycleBroadcast::Reloaded(enabled_ids) => {
                self.plugin_ui.active_slider_drag = None;
                self.plugin_ui.inline_svgs.clear_all();
                self.text_inputs
                    .retain_enabled_sidebar_fields(|pid| enabled_ids.iter().any(|id| id == pid));
            }
            PluginLifecycleBroadcast::ResetAppearance(cleared_ids) => {
                for pid in cleared_ids {
                    self.clear_plugin_sidebar_runtime(pid);
                }
                self.plugin_ui.active_slider_drag = None;
            }
        }
        self.poll_plugins(window, cx);
        let detail_missing = self
            .overlays
            .plugin_detail
            .as_deref()
            .is_some_and(|id| !self.app.plugins().list().iter().any(|info| info.id == id));
        if detail_missing {
            self.overlays.plugin_detail = None;
            self.overlays.reset_settings_scroll();
        }
        self.reconcile_plugin_presets(Some(window), cx);
        self.sync_theme_tokens(cx);
        self.sync_viewport_effects(cx);
        self.notify_ui(cx);
    }

    pub(super) fn trigger_github_plugin_update_check(
        &mut self,
        only_plugin: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let wid = self.window_id;
        WindowManager::set_plugin_updater_target(wid, cx);
        let (started, count) =
            self.app
                .check_github_plugin_updates(true, only_plugin, Instant::now());
        if started {
            cx.defer(move |cx| WindowManager::broadcast_github_mirror(wid, cx));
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
        let wid = self.window_id;
        WindowManager::set_plugin_updater_target(wid, cx);
        let out = self.app.open_plugin_github_review(plugin_id);
        self.apply_plugin_outcome(out, Some(window), cx);
        cx.defer(move |cx| WindowManager::broadcast_github_mirror(wid, cx));
        self.notify_ui(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{should_clear_slider_drag, sidebar_slider_drag_owner};

    #[test]
    fn sidebar_slider_drag_owner_parses_length_prefixed_plugin_ids() {
        assert_eq!(
            sidebar_slider_drag_owner("sb:11:iris.guides:0:2"),
            Some("iris.guides")
        );
        assert_eq!(
            sidebar_slider_drag_owner("sb:7:foo:bar:1:0"),
            Some("foo:bar")
        );
        assert_eq!(
            sidebar_slider_drag_owner("md:11:iris.guides:4:auth:0"),
            None
        );
        assert_eq!(sidebar_slider_drag_owner("sb:99:short:0:0"), None);
    }

    #[test]
    fn slider_drag_clearing_preserves_active_sidebar_drags_and_clears_modal_or_removed_panels() {
        let sb_scope = Some("sb:11:iris.guides:0:1");
        let md_scope = Some("md:11:iris.guides:4:auth:0");

        // Sidebar drag survives when no modal is open and owning panel remains present.
        assert!(!should_clear_slider_drag(
            sb_scope,
            false,
            false,
            false,
            |pid| pid == "iris.guides"
        ));
        // Sidebar drag clears on overlay close, modal open, consent open, or panel removal.
        assert!(should_clear_slider_drag(
            sb_scope,
            true,
            false,
            false,
            |_| true
        ));
        assert!(should_clear_slider_drag(
            sb_scope,
            false,
            true,
            false,
            |_| true
        ));
        assert!(should_clear_slider_drag(
            sb_scope,
            false,
            false,
            true,
            |_| true
        ));
        assert!(should_clear_slider_drag(
            sb_scope,
            false,
            false,
            false,
            |pid| pid == "other.plugin"
        ));

        // Modal drag stays alive while modal is open and clears when modal closes or consent opens.
        assert!(!should_clear_slider_drag(
            md_scope,
            false,
            false,
            true,
            |_| false
        ));
        assert!(should_clear_slider_drag(
            md_scope,
            false,
            false,
            false,
            |_| true
        ));
        assert!(should_clear_slider_drag(
            md_scope,
            false,
            true,
            true,
            |_| true
        ));
        assert!(should_clear_slider_drag(
            md_scope,
            true,
            false,
            true,
            |_| true
        ));
    }
}
