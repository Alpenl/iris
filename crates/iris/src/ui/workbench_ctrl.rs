//! GPUI workbench bridge: applies [`iris_app::WorkbenchDomainChanges`] onto
//! `ThemeTokens`, `ThemeFonts`, `rebind_keys`, `always_on_top`, and UI repaint
//! notifications, delegating all settings/theme/chrome-style logic to [`iris_app::AppModel`].

use std::time::{Duration, Instant};

use gpui::{Context, Window};
use iris_api::TitlebarMode;
use iris_app::WorkbenchDomainChanges;
use iris_core::catalog::SidebarMode;
use iris_core::library::{SortBy, SortOrder};
use iris_core::locale::UiLocale;
use iris_core::settings::{ChromeStylePreference, FitWindowToVideoPreference};

use super::WindowShell;
use super::actions::{app_menus, rebind_keys};
use super::chrome::DirectoryPopup;
use crate::platform;
use crate::theme::{ActiveLocale, ThemeFonts, ThemeTokens};

impl WindowShell {
    pub(super) fn sync_theme_tokens(&mut self, cx: &mut Context<Self>) {
        let (theme_id, plugin_theme, scale) = self.app.select_active_theme();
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
        self.sync_shell_sidebar_width_hint();
        let now_hidden = self.effective_shell_config().titlebar == TitlebarMode::Hidden;
        let entered_hidden = !self.chrome.last_titlebar_hidden && now_hidden;
        self.chrome.last_titlebar_hidden = now_hidden;
        if entered_hidden && !self.chrome.shown_minimal_sidebar_hint {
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
        window: Option<&mut Window>,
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
        }
        if changes.theme_changed || changes.layout_changed {
            if self.chrome.startup_synced {
                self.sync_shell_transitions(cx);
            }
            if !self.auto_hide_chrome_active() || !self.dock_is_visible() {
                self.chrome.chrome_visible = false;
            }
            if platform::IS_MACOS {
                self.chrome.traffic_lights_epoch = self.chrome.traffic_lights_epoch.wrapping_add(1);
                if let Some(w) = window.as_deref() {
                    self.sync_macos_traffic_lights(w, cx);
                }
                if self.macos_titlebar_hover_poll_active() {
                    self.arm_chrome_hide(cx);
                }
            }
            if let Some(w) = window.as_deref() {
                self.sync_window_fit(w, cx);
            } else {
                self.schedule_sync_window_fit(cx);
            }
            self.sync_viewport_effects(cx);
        }
        if changes.locale_changed
            || changes.theme_changed
            || changes.always_on_top_changed.is_some()
            || changes.layout_changed
        {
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

    pub(in crate::ui) fn set_chrome_style_pref(
        &mut self,
        pref: ChromeStylePreference,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let wb = self.app.set_chrome_style(pref);
        self.apply_workbench_changes(wb, window, cx);
        if self.auto_hide_chrome_active() && self.dock_is_visible() {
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

    /// Guardrail #3: One-click safety escape that disables `UiTheme` plugins, clears
    /// chrome style overrides, and restores the default Graphite appearance.
    pub(super) fn reset_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlays.close_all();
        self.text_inputs.active_form_key = None;
        self.text_inputs.form_fields.remove("settings:ui-font");
        self.text_inputs.form_fields.remove("settings:mono-font");
        self.text_inputs.form_fields.remove("settings:sub-font");
        self.text_inputs
            .form_fields
            .remove("settings:global-search");
        self.text_inputs
            .form_fields
            .remove("settings:shortcut-filter");
        self.text_inputs
            .form_fields
            .remove("settings:plugin-dir-search");
        self.focus.focus(window);
        let outcome = self.app.reset_appearance(Instant::now());
        for pid in &outcome.cleared_sidebar_plugins {
            self.text_inputs.clear_plugin_sidebar_fields(pid);
            self.evict_plugin_inline_svgs(pid, Some(window), cx);
        }
        self.apply_plugin_outcome(outcome.plugin_outcome, Some(window), cx);
        self.apply_workbench_changes(outcome.workbench, Some(window), cx);
        self.notify_ui(cx);
        let loc = self.ui_locale();
        self.show_toast(
            loc.pick("已恢复默认石墨外观", "Restored default Graphite appearance"),
            cx,
        );
    }

    pub(super) fn set_sidebar_mode(&mut self, mode: SidebarMode, cx: &mut Context<Self>) {
        self.app.set_sidebar_mode(mode);
        if !self.chrome.fullscreen {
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
}
