//! GPUI workbench bridge: applies [`iris_app::WorkbenchDomainChanges`] onto
//! `ThemeTokens`, `ThemeFonts`, `rebind_keys`, `always_on_top`, and UI repaint
//! notifications, delegating all settings/theme/chrome-style logic to [`iris_app::AppModel`].

use std::time::{Duration, Instant};

use gpui::{Context, Window};
use iris_api::TitlebarMode;
use iris_app::{
    EffectiveShellConfig, PresetSwitchOutcome, WorkbenchDomainChanges, WorkbenchSyncSnapshot,
};
use iris_core::catalog::SidebarMode;
use iris_core::library::{SortBy, SortOrder};
use iris_core::locale::UiLocale;
use iris_core::preset::PresetCaptureScope;
use iris_core::settings::{DockStyle, FitWindowToVideoPreference, WindowFrame};

use super::WindowShell;
use super::actions::{app_menus, rebind_keys};
use super::chrome::DirectoryPopup;
use super::state::{AppearanceView, BuiltinDialog, SettingsTab, settings_keys};
use super::strings::{presets as p_str, settings as s_str};
use super::window_manager::{PluginLifecycleBroadcast, WindowManager};
use crate::platform;
use crate::theme::{ActiveLocale, ThemeFonts, ThemeTokens};

impl WindowShell {
    pub(super) fn sync_theme_tokens(&mut self, cx: &mut Context<Self>) {
        let (theme_id, plugin_theme, scale) = self.app.select_active_theme();
        self.chrome.cached_shell_config =
            EffectiveShellConfig::resolve(self.settings(), plugin_theme.as_ref());
        // Never let a newly opening secondary window (before plugin replay) or a disconnected
        // 5th+ native-only window clobber sibling windows' active global plugin theme/icons
        // with a Graphite fallback.
        let preserve_peer_plugin_theme = plugin_theme.is_none()
            && theme_id.starts_with("plugin:")
            && WindowManager::has_other_windows(self.window_id, cx)
            && (!self.plugins().window().is_connected()
                || theme_id
                    .strip_prefix("plugin:")
                    .is_some_and(|pid| self.plugins().is_plugin_attaching_or_loading(pid)));
        if preserve_peer_plugin_theme {
            if self.chrome.startup_synced {
                self.sync_shell_transitions(cx);
            }
            return;
        }
        let _ = crate::assets::set_theme_icon_overrides(plugin_theme.as_ref().map(|p| &p.icons));
        let tokens = ThemeTokens::resolve_scaled(&theme_id, plugin_theme.as_ref(), scale);
        let fonts = ThemeFonts::resolve(
            &self.settings().ui_font,
            &self.settings().mono_font,
            plugin_theme.as_ref(),
        );
        cx.set_global(tokens);
        cx.set_global(fonts);
        if self.chrome.startup_synced {
            self.sync_shell_transitions(cx);
        }
    }

    pub(in crate::ui) fn sync_shell_transitions(&mut self, cx: &mut Context<Self>) {
        self.reconcile_app_menu();
        let now_hidden = self.effective_shell_config().titlebar == TitlebarMode::Hidden;
        let entered_hidden = !self.chrome.last_titlebar_hidden && now_hidden;
        self.chrome.last_titlebar_hidden = now_hidden;
        if entered_hidden && !self.chrome.shown_minimal_sidebar_hint && !self.sidebar_is_visible() {
            self.chrome.shown_minimal_sidebar_hint = true;
            let loc = self.ui_locale();
            let key = self.key_hint("toggle_directory");
            let msg =
                super::strings::chrome::minimal_sidebar_hint(loc, key.as_ref().map(AsRef::as_ref));
            self.show_osd_for(msg, Duration::from_millis(4200), cx);
        }
    }

    /// Applies pure headless [`WorkbenchDomainChanges`] onto GPUI globals, key bindings,
    /// platform window attributes, and notifies the window when changed.
    pub(in crate::ui) fn apply_workbench_changes(
        &mut self,
        changes: WorkbenchDomainChanges,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if changes.keymap_changed {
            rebind_keys(cx, self.keymap());
        }
        if changes.locale_changed {
            let loc = self.app.active_ui_locale();
            cx.set_global(ActiveLocale(loc));
        }
        if changes.keymap_changed || changes.locale_changed {
            cx.set_menus(app_menus(self.ui_locale()));
            platform::mark_app_menus_dirty();
        }
        if let Some(pinned) = changes.always_on_top_changed
            && let Some(w) = window.as_deref()
            && !(platform::IS_MACOS && w.is_fullscreen())
        {
            platform::set_always_on_top(w, pinned);
        }
        if changes.theme_changed {
            self.sync_theme_tokens(cx);
            if self.auto_hide_chrome_active() && self.dock_is_visible() {
                self.reveal_dock(cx);
            }
        } else if changes.layout_changed {
            self.refresh_cached_shell_config();
            if self.chrome.startup_synced {
                self.sync_shell_transitions(cx);
            }
        }
        if changes.theme_changed || changes.layout_changed {
            if !self.auto_hide_chrome_active() || !self.dock_is_visible() {
                self.chrome.chrome_visible = false;
            }
            if !self.chrome.startup_synced {
                self.reconcile_app_menu();
            }
            if platform::IS_MACOS {
                self.chrome.traffic_lights_epoch = self.chrome.traffic_lights_epoch.wrapping_add(1);
                if let Some(w) = window.as_deref() {
                    self.sync_macos_traffic_lights(w, cx);
                }
            }
            if self.titlebar_hover_poll_active() {
                self.arm_chrome_hide(cx);
            }
            if let Some(size) = changes.window_resize {
                self.apply_preset_window_resize(size, window.as_deref_mut(), cx);
            } else if let Some(w) = window.as_deref() {
                self.sync_window_fit(w, cx);
            } else {
                self.schedule_sync_window_fit(cx);
            }
            self.sync_viewport_effects(cx);
        } else if let Some(size) = changes.window_resize {
            self.apply_preset_window_resize(size, window.as_deref_mut(), cx);
        }
        if changes.locale_changed
            || changes.theme_changed
            || changes.always_on_top_changed.is_some()
            || changes.layout_changed
        {
            self.broadcast_workspace_changed_now(window, cx);
        }
        if changes.changed {
            WindowManager::defer_workbench_sync(self, cx);
            self.notify_ui(cx);
        }
    }

    /// Applies a [`WorkbenchSyncSnapshot`] broadcast from a sibling window without writing
    /// to disk or re-broadcasting, keeping global preferences/themes/keymaps synchronized
    /// while preserving window-local layout/geometry/pin state.
    pub(super) fn apply_synced_workbench_snapshot(
        &mut self,
        snap: &WorkbenchSyncSnapshot,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let was_private = self.settings().privacy_mode;
        let changes = self.app.apply_workbench_sync_snapshot(snap);
        self.apply_privacy_transition(was_private, cx);
        if changes.theme_changed {
            self.sync_theme_tokens(cx);
            if self.auto_hide_chrome_active() && self.dock_is_visible() {
                self.reveal_dock(cx);
            }
        } else if changes.layout_changed {
            self.refresh_cached_shell_config();
            if self.chrome.startup_synced {
                self.sync_shell_transitions(cx);
            }
        }
        if changes.theme_changed || changes.layout_changed {
            if !self.auto_hide_chrome_active() || !self.dock_is_visible() {
                self.chrome.chrome_visible = false;
            }
            if platform::IS_MACOS {
                self.chrome.traffic_lights_epoch = self.chrome.traffic_lights_epoch.wrapping_add(1);
                if let Some(w) = window.as_deref() {
                    self.sync_macos_traffic_lights(w, cx);
                }
            }
            if let Some(w) = window.as_deref() {
                self.sync_window_fit(w, cx);
            } else {
                self.schedule_sync_window_fit(cx);
            }
            self.sync_viewport_effects(cx);
        }
        if changes.locale_changed || changes.theme_changed || changes.layout_changed {
            self.broadcast_workspace_changed_now(window, cx);
        }
        if changes.changed {
            self.notify_ui(cx);
        }
    }

    /// Selects a built-in or `"plugin:<id>"` theme strictly through [`AppModel::set_theme_id`],
    /// showing a localized error toast if `Capability::UiTheme` is denied.
    pub(in crate::ui) fn select_theme_id(
        &mut self,
        theme_id: &str,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        match self.app.set_theme_id(theme_id) {
            Ok(wb) => {
                self.apply_workbench_changes(wb, window, cx);
                true
            }
            Err(err) => {
                self.show_error_toast(err.message, cx);
                false
            }
        }
    }

    pub(in crate::ui) fn set_window_frame_pref(
        &mut self,
        frame: WindowFrame,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let entering_frameless = self.settings().window_frame != WindowFrame::Frameless
            && frame == WindowFrame::Frameless;
        let wb = self.app.set_window_frame(frame);
        self.apply_workbench_changes(wb, window.as_deref_mut(), cx);
        if entering_frameless {
            if let Some(w) = window.as_deref() {
                self.fit_window_to_active_video_once(w, cx);
            } else {
                self.schedule_fit_window_to_active_video_once(cx);
            }
        }
    }

    /// Flips between the standard titlebar and frameless window (palette, shortcut, context menu).
    pub(in crate::ui) fn toggle_window_frame(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let next = match self.settings().window_frame {
            WindowFrame::Standard => WindowFrame::Frameless,
            WindowFrame::Frameless => WindowFrame::Standard,
        };
        self.set_window_frame_pref(next, window, cx);
    }

    pub(in crate::ui) fn set_dock_style_pref(
        &mut self,
        style: DockStyle,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let wb = self.app.set_dock_style(style);
        self.apply_workbench_changes(wb, window, cx);
        if self.auto_hide_chrome_active() && self.dock_is_visible() {
            self.reveal_dock(cx);
        }
    }

    pub(in crate::ui) fn set_window_layout_pref(
        &mut self,
        frame: WindowFrame,
        style: DockStyle,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let entering_frameless = self.settings().window_frame != WindowFrame::Frameless
            && frame == WindowFrame::Frameless;
        let dock_changed = self.settings().dock_style != style;
        let wb = self.app.set_window_layout(frame, style);
        self.apply_workbench_changes(wb, window.as_deref_mut(), cx);
        if entering_frameless {
            if let Some(w) = window.as_deref() {
                self.fit_window_to_active_video_once(w, cx);
            } else {
                self.schedule_fit_window_to_active_video_once(cx);
            }
        }
        if dock_changed && self.auto_hide_chrome_active() && self.dock_is_visible() {
            self.reveal_dock(cx);
        }
    }

    pub(in crate::ui) fn set_fit_window_to_video_pref(
        &mut self,
        pref: FitWindowToVideoPreference,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let wb = self.app.set_fit_window_to_video(pref);
        self.apply_workbench_changes(wb, window, cx);
    }

    /// Both edges invalidate the local preview generation. Only the initiating
    /// window also clears the system's recent documents when entering privacy.
    pub(super) fn apply_privacy_transition(&mut self, was_private: bool, cx: &mut Context<Self>) {
        if was_private != self.settings().privacy_mode {
            self.stop_slideshow();
            self.clear_history_previews(cx);
        }
    }

    pub(super) fn clear_history_previews(&mut self, cx: &mut Context<Self>) {
        self.photo_transfer.clear();
        // Invalidate the pending local open with its decode. Otherwise its
        // prepared item can still commit through mpv and refill cleared history.
        let playback = self.app.playback_mut();
        playback.cancel_in_flight_load(false);
        playback.dismiss_failed_photo();
        self.photos.clear_history();
        self.sync_native_photo(cx);
        self.catalog_ui.hovered_recent_row = None;
        self.video_preview.clear_caches();
        self.catalog_ui.gallery.reset();
        self.catalog_ui.thumbs.clear();
        self.ensure_filmstrip_thumbnails(cx);
    }

    pub(in crate::ui) fn set_privacy_mode(
        &mut self,
        enabled: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.overlays.close_app_menu();
        let was_private = self.settings().privacy_mode;
        let wb = self.app.set_privacy_mode(enabled);
        let changed = wb.changed;
        self.apply_privacy_transition(was_private, cx);
        if changed && enabled {
            platform::clear_os_recent_documents();
        }
        self.apply_workbench_changes(wb, window, cx);
        if changed {
            let loc = self.ui_locale();
            let wb = self.app.workbench();
            if wb.settings_save_pending() || wb.is_settings_write_blocked() {
                self.show_error_toast(
                    if enabled {
                        loc.pick(
                            "隐私模式已开启，但设置未保存。重启后请检查隐私模式。",
                            "Privacy mode is on but could not be saved. Check it after restarting.",
                        )
                    } else {
                        loc.pick(
                            "隐私模式已关闭，但设置未保存。重启后请检查隐私模式。",
                            "Privacy mode is off but could not be saved. Check it after restarting.",
                        )
                    },
                    cx,
                );
                return;
            }
            self.show_toast(
                if enabled {
                    loc.pick(
                        "隐私模式已开启，已暂停记录播放历史",
                        "Privacy mode is on. Playback history is paused.",
                    )
                } else {
                    loc.pick("已关闭隐私模式", "Privacy Mode Disabled")
                },
                cx,
            );
        }
    }

    pub(in crate::ui) fn clear_recent_and_os_history(&mut self, cx: &mut Context<Self>) {
        let result = self.app.clear_recent();
        if result.is_ok() {
            WindowManager::broadcast_history_cleared(self.window_id, cx);
            self.clear_history_previews(cx);
        }
        // System recent documents are a separate best-effort request.
        platform::clear_os_recent_documents();
        let loc = self.ui_locale();
        match result {
            Ok(()) => self.show_toast(s_str::recent_history_cleared(loc), cx),
            Err(err) => {
                log::warn!("failed to clear recent media history: {:?}", err.kind());
                self.show_error_toast(s_str::recent_history_clear_error(loc, err.kind()), cx);
            }
        }
        self.notify_ui(cx);
    }

    /// Guardrail #3: One-click safety escape that disables `UiTheme` plugins, clears
    /// chrome style overrides, and restores the default Graphite appearance.
    pub(super) fn reset_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlays.close_all();
        self.catalog_ui.sidebar_kb_active = false;
        self.text_inputs.active_form_key = None;
        settings_keys::clear_all(&mut self.text_inputs);
        self.focus.focus(window);
        let outcome = self.app.reset_appearance(Instant::now());
        for pid in &outcome.cleared_sidebar_plugins {
            self.clear_plugin_sidebar_runtime(pid);
        }
        let cleared_ids = outcome.cleared_sidebar_plugins.clone();
        self.apply_plugin_outcome(outcome.plugin_outcome, Some(window), cx);
        self.apply_workbench_changes(outcome.workbench, Some(window), cx);
        let wid = self.window_id;
        cx.defer(move |cx| {
            WindowManager::broadcast_plugin_lifecycle(
                wid,
                PluginLifecycleBroadcast::ResetAppearance(cleared_ids),
                cx,
            );
        });
        self.notify_ui(cx);
        let loc = self.ui_locale();
        self.show_toast(
            loc.pick("已恢复默认石墨外观", "Restored default Graphite appearance"),
            cx,
        );
    }

    pub(super) fn set_sidebar_mode(&mut self, mode: SidebarMode, cx: &mut Context<Self>) {
        self.app.set_sidebar_mode(mode);
        if !self.sidebar_floats() {
            if let Some(wb) = self.app.workbench_mut().ensure_docked_directory_open() {
                self.apply_workbench_changes(wb, None, cx);
            }
        } else {
            self.overlays.dir_popup = DirectoryPopup::Manual;
            self.wake_cursor(cx);
        }
        self.sync_view_timer(cx);
        self.broadcast_workspace_changed_now(None, cx);
        self.notify_ui(cx);
    }

    pub(super) fn cycle_sort(&mut self, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
        let (next_sort, wb) = self.app.cycle_sort();
        self.catalog_ui.dir_focus_index = None;
        if !self.catalog().is_favorite_scan_in_flight() {
            self.catalog_ui.favorite_scan = None;
        }
        self.ensure_filmstrip_thumbnails(cx);
        let notified = wb.changed;
        self.apply_workbench_changes(wb, None, cx);
        if !notified {
            self.notify_ui(cx);
        }
        let prefix = match loc {
            UiLocale::ZhHans => "排序",
            UiLocale::En => "Sort",
        };
        let label = match next_sort {
            Some((next_by, next_ord)) => {
                let by_str = match next_by {
                    SortBy::Name => loc.pick("名称", "Name"),
                    SortBy::Modified => loc.pick("修改时间", "Modified"),
                    SortBy::Size => loc.pick("文件大小", "Size"),
                    SortBy::DateTaken => loc.pick("拍摄时间", "Date taken"),
                };
                let ord_str = if next_ord == SortOrder::Asc {
                    loc.pick("升序", "Asc")
                } else {
                    loc.pick("降序", "Desc")
                };
                format!("{prefix} · {by_str} {ord_str}")
            }
            None => format!("{prefix} · {}", loc.pick("默认顺序", "Source Order")),
        };
        self.show_toast(label, cx);
    }

    pub(in crate::ui) fn current_window_size_for_preset(
        &self,
        window: Option<&Window>,
    ) -> Option<(f32, f32)> {
        if let Some(w) = window
            && !w.is_fullscreen()
            && !platform::is_window_maximized(w)
        {
            let b = w.bounds();
            let (width, height) = (f32::from(b.size.width), f32::from(b.size.height));
            if width.is_finite() && height.is_finite() && width >= 480. && height >= 300. {
                return Some((width, height));
            }
        }
        self.chrome.geometry.last_window_size()
    }

    pub(in crate::ui) fn active_preset_localized_name(&self) -> String {
        let loc = self.ui_locale();
        let active_id = self.settings().active_preset.as_str();
        self.app
            .find_preset(active_id)
            .map(|p| p_str::preset_display_name(loc, &p))
            .unwrap_or_else(|| p_str::default_preset_name(loc).to_owned())
    }

    pub(in crate::ui) fn apply_preset_switch_outcome(
        &mut self,
        outcome: PresetSwitchOutcome,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
        toast: Option<String>,
    ) {
        self.overlays.close_menus();
        for pid in &outcome.cleared_sidebar_plugins {
            self.clear_plugin_sidebar_runtime(pid);
        }
        let _ = settings_keys::clear_font_drafts(&mut self.text_inputs);
        for err in &outcome.command_errors {
            log::warn!("preset playback command failed: {err:#}");
        }
        self.apply_plugin_outcome(outcome.plugin_outcome, window.as_deref_mut(), cx);
        self.apply_workbench_changes(outcome.workbench, window.as_deref_mut(), cx);
        if !self.sidebar_is_visible() {
            self.catalog_ui.sidebar_kb_active = false;
        } else if self.catalog_ui.sidebar_kb_active {
            self.sync_sidebar_kb_cursor();
        }
        self.sync_view_timer(cx);
        self.ensure_filmstrip_thumbnails(cx);
        if let Some(w) = window {
            self.reconcile_input_focus(w, cx);
        } else {
            self.chrome.pending_focus_reconcile = true;
        }
        if let Some(msg) = toast {
            self.show_toast(msg, cx);
        }
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn activate_preset(
        &mut self,
        id: &str,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let win_size = self.current_window_size_for_preset(window.as_deref());
        let Some(outcome) = self.app.switch_preset(id, win_size, Instant::now()) else {
            return;
        };
        let loc = self.ui_locale();
        let name = self
            .app
            .find_preset(&outcome.active_preset_id)
            .map(|p| p_str::preset_display_name(loc, &p))
            .unwrap_or_else(|| outcome.active_preset_name.clone());
        self.apply_preset_switch_outcome(
            outcome,
            window,
            cx,
            Some(p_str::switched_toast(loc, &name)),
        );
    }

    pub(in crate::ui) fn cycle_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next_id = self.app.next_preset_id();
        self.activate_preset(&next_id, Some(window), cx);
    }

    pub(in crate::ui) fn reapply_active_preset(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let win_size = self.current_window_size_for_preset(window.as_deref());
        let Some(outcome) = self.app.reapply_active_preset(win_size, Instant::now()) else {
            return;
        };
        let loc = self.ui_locale();
        let name = self
            .app
            .find_preset(&outcome.active_preset_id)
            .map(|p| p_str::preset_display_name(loc, &p))
            .unwrap_or_else(|| outcome.active_preset_name.clone());
        self.apply_preset_switch_outcome(
            outcome,
            window,
            cx,
            Some(p_str::reapplied_toast(loc, &name)),
        );
    }

    pub(in crate::ui) fn update_preset_from_current(
        &mut self,
        id: &str,
        window: Option<&Window>,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let Some(existing) = self.app.find_preset(id) else {
            return;
        };
        let scope = PresetCaptureScope {
            layout: existing.layout.is_some()
                || (existing.playback.is_none() && existing.plugins.is_none()),
            window_size: existing
                .layout
                .as_ref()
                .is_some_and(|l| l.window_size.is_some()),
            playback: existing.playback.is_some(),
            plugins: existing.plugins.is_some(),
        };
        let win_size = self.current_window_size_for_preset(window);
        match self.app.update_preset_from_current(id, scope, win_size) {
            Ok(Some(wb)) => {
                self.apply_workbench_changes(wb, None, cx);
                self.show_toast(p_str::updated_toast(loc, &existing.name), cx);
            }
            Ok(None) => {}
            Err(_) => {
                let msg = if self.app.workbench().is_presets_write_blocked() {
                    p_str::write_blocked_error(loc)
                } else {
                    p_str::save_preset_failed_error(loc)
                };
                self.show_error_toast(msg, cx);
            }
        }
    }

    pub(in crate::ui) fn duplicate_preset_as_custom(
        &mut self,
        source_id: &str,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let Some(source) = self.app.find_preset(source_id) else {
            return;
        };
        let src_name = p_str::preset_display_name(loc, &source);
        let new_name = p_str::duplicate_copy_name(loc, &src_name);
        let win_size = self.current_window_size_for_preset(window.as_deref());
        match self
            .app
            .duplicate_preset_as_custom(source_id, &new_name, win_size, Instant::now())
        {
            Ok(saved) => {
                self.apply_preset_switch_outcome(
                    saved.switched,
                    window,
                    cx,
                    Some(p_str::duplicated_toast(loc, &saved.saved_name)),
                );
            }
            Err(_) => {
                let msg = if self.app.workbench().is_presets_write_blocked() {
                    p_str::write_blocked_error(loc)
                } else {
                    p_str::save_preset_failed_error(loc)
                };
                self.show_error_toast(msg, cx);
            }
        }
    }

    pub(in crate::ui) fn delete_custom_preset(
        &mut self,
        id: &str,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let deleted_name = self
            .app
            .find_preset(id)
            .map(|p| p_str::preset_display_name(loc, &p))
            .unwrap_or_else(|| id.to_owned());
        let win_size = self.current_window_size_for_preset(window.as_deref());
        match self.app.delete_custom_preset(id, win_size, Instant::now()) {
            Ok(Some(outcome)) => {
                self.apply_workbench_changes(outcome.workbench, window.as_deref_mut(), cx);
                if let Some(fallback) = outcome.fallback_switch {
                    self.apply_preset_switch_outcome(fallback, window, cx, None);
                }
                self.show_toast(p_str::deleted_toast(loc, &deleted_name), cx);
                self.notify_ui(cx);
            }
            Ok(None) => {}
            Err(_) => {
                let msg = if self.app.workbench().is_presets_write_blocked() {
                    p_str::write_blocked_error(loc)
                } else {
                    p_str::save_preset_failed_error(loc)
                };
                self.show_error_toast(msg, cx);
            }
        }
    }

    pub(in crate::ui) fn reconcile_plugin_presets(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let win_size = self.current_window_size_for_preset(window.as_deref());
        let Some(outcome) = self.app.reconcile_plugin_presets(win_size, Instant::now()) else {
            return;
        };
        let loc = self.ui_locale();
        let toast = (outcome.active_preset_id == "default")
            .then(|| p_str::fallback_default_toast(loc).to_owned());
        self.apply_preset_switch_outcome(outcome, window, cx, toast);
    }

    pub(in crate::ui) fn open_save_preset_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.close_app_menu();
        self.open_builtin_dialog(
            BuiltinDialog::SavePreset {
                scope: PresetCaptureScope::default(),
            },
            window,
            cx,
        );
    }

    pub(in crate::ui) fn open_edit_preset_dialog(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.close_app_menu();
        self.open_builtin_dialog(BuiltinDialog::EditPreset { id: id.to_owned() }, window, cx);
    }

    pub(in crate::ui) fn open_presets_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.close_app_menu();
        self.overlays.appearance_view = AppearanceView::Presets;
        self.open_settings_tab(Some(SettingsTab::Appearance), Some(window), cx);
        self.focus.focus(window);
        self.reconcile_input_focus(window, cx);
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }
}
