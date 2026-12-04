//! GPUI workbench bridge: applies [`iris_app::WorkbenchDomainChanges`] onto
//! `ThemeTokens`, `rebind_keys`, window resize / `always_on_top`, and UI repaint
//! notifications, delegating all preset/settings/baseline logic to [`iris_app::AppModel`].

use std::time::Instant;

use gpui::{Context, Window, px, size};
use iris_api::{BarPlacement, BarSpec, ShellLayoutSpec};
use iris_app::WorkbenchDomainChanges;
use iris_core::library::{Kind, SortBy, SortOrder};
use iris_core::locale::UiLocale;
use iris_core::preset::{PresetCaptureScope, SidebarMode};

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
            cx.set_menus(app_menus(loc));
        }
        if let Some(pinned) = changes.always_on_top_changed
            && let Some(w) = window.as_deref_mut()
        {
            platform::set_always_on_top(w, pinned);
        }
        if let Some((rw, rh)) = changes.window_resize {
            if self.chrome.fullscreen || window.as_deref().is_some_and(Window::is_fullscreen) {
                self.chrome.pending_window_size = Some((rw, rh));
            } else if let Some(w) = window {
                w.resize(size(px(rw), px(rh)));
                self.chrome.last_window_size = Some((rw, rh));
            }
        }
        if changes.theme_changed {
            self.sync_theme_tokens(cx);
        }
        if changes.theme_changed || changes.layout_changed {
            self.sync_viewport_effects(cx);
        }
        if changes.changed {
            self.notify_ui(cx);
        }
    }

    pub(super) fn effective_hide_titlebar(&self) -> bool {
        self.app.effective_hide_titlebar()
    }

    pub(super) fn effective_floating_dock(&self) -> bool {
        self.app.effective_floating_dock()
    }

    pub(super) fn effective_show_titlebar_meta(&self) -> bool {
        self.app.effective_show_titlebar_meta()
    }

    pub(super) fn effective_compact_controls(&self) -> bool {
        self.app.effective_compact_controls()
    }

    pub(in crate::ui) fn effective_shell_layout(&self) -> ShellLayoutSpec {
        self.app.effective_shell_layout()
    }

    pub(in crate::ui) fn effective_active_dock(&self) -> BarSpec {
        let layout = self.effective_shell_layout();
        let kind = self.playback_view().kind();
        let fullscreen = self.chrome.fullscreen;
        if fullscreen && let Some(fs_bar) = layout.dock_fullscreen {
            return fs_bar;
        }
        let mut bar = match kind {
            Some(Kind::Audio) => layout.dock_audio.or(layout.dock_video),
            Some(Kind::Photo) => layout.dock_photo.or(layout.dock_video),
            _ => layout.dock_video,
        }
        .unwrap_or_default();
        if fullscreen {
            bar.placement = match bar.placement {
                BarPlacement::TopDocked | BarPlacement::TopFloating => BarPlacement::TopFloating,
                _ => BarPlacement::BottomFloating,
            };
        }
        bar
    }

    pub(in crate::ui) fn effective_dock_height(&self, t: ThemeTokens) -> f32 {
        let bar = self.effective_active_dock();
        if !bar.visible {
            return 0.;
        }
        let base = f32::from(t.dock_h);
        if bar.rows.len() >= 2 {
            let timeline_only_top = bar.rows[0].len() == 1
                && matches!(
                    bar.rows[0][0],
                    iris_api::LayoutItem::Control {
                        id: iris_api::HostControlId::Timeline,
                        ..
                    }
                );
            if timeline_only_top {
                base + 22.
            } else {
                base + 34.
            }
        } else {
            base
        }
    }

    /// Guardrail #3: One-click safety escape that disables `UiTheme` plugins, clears
    /// frameless/chrome overrides, and restores the default Graphite theme.
    pub(super) fn reset_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlays.close_all();
        self.text_inputs.active_form_key = None;
        self.focus.focus(window);
        let outcome = self.app.reset_appearance(Instant::now());
        for pid in &outcome.cleared_sidebar_plugins {
            self.text_inputs.clear_plugin_sidebar_fields(pid);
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
            self.bump_activity(cx);
        }
        self.sync_view_timer(cx);
        self.notify_ui(cx);
    }

    fn current_windowed_size(&self, window: &Window) -> Option<(f32, f32)> {
        let size = window.viewport_size();
        self.chrome.pending_window_size.or_else(|| {
            if window.is_fullscreen() || window.is_maximized() {
                self.chrome.last_window_size
            } else {
                Some((f32::from(size.width), f32::from(size.height)))
            }
        })
    }

    pub(super) fn activate_preset(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let preset_name =
            super::strings::presets::preset_name_by_id(loc, self.presets(), id).to_string();
        let win_sz = self.current_windowed_size(window);
        let Some(outcome) = self.app.activate_preset(id, win_sz, Instant::now()) else {
            let prefix = loc.pick("未找到预设", "Preset not found");
            self.show_toast(format!("{prefix} · {id}"), cx);
            return;
        };
        for pid in &outcome.cleared_sidebar_plugins {
            self.text_inputs.clear_plugin_sidebar_fields(pid);
        }
        for err in &outcome.command_errors {
            log::warn!("preset player command failed: {err:#}");
            self.show_error_toast(super::strings::errors::player_action_error(loc, err), cx);
        }
        self.apply_plugin_outcome(outcome.plugin_outcome, Some(window), cx);
        self.apply_workbench_changes(outcome.workbench, Some(window), cx);
        self.sync_favorite_scan_handle();
        self.ensure_filmstrip_thumbnails(cx);
        self.overlays.popover = None;
        self.sync_view_timer(cx);
        self.notify_ui(cx);
        let prefix = loc.pick("已切换预设", "Switched preset");
        self.show_toast(format!("{prefix} · {preset_name}"), cx);
    }

    pub(super) fn save_current_as_preset(
        &mut self,
        name: String,
        description: String,
        scope: PresetCaptureScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let win_sz = self.current_windowed_size(window);
        let saved = self.app.save_current_as_preset(
            name,
            description,
            scope,
            super::strings::presets::default_custom_preset_name(loc),
            win_sz,
            Instant::now(),
        );
        for pid in &saved.switched.cleared_sidebar_plugins {
            self.text_inputs.clear_plugin_sidebar_fields(pid);
        }
        for err in &saved.switched.command_errors {
            log::warn!("preset player command failed: {err:#}");
            self.show_error_toast(super::strings::errors::player_action_error(loc, err), cx);
        }
        self.apply_plugin_outcome(saved.switched.plugin_outcome, Some(window), cx);
        self.apply_workbench_changes(saved.switched.workbench, Some(window), cx);
        self.sync_favorite_scan_handle();
        self.ensure_filmstrip_thumbnails(cx);
        self.overlays.popover = None;
        self.sync_view_timer(cx);
        self.notify_ui(cx);
        let prefix = loc.pick("已保存预设", "Saved preset");
        self.show_toast(format!("{prefix} · {}", saved.saved_name), cx);
    }

    pub(super) fn update_preset_from_current(
        &mut self,
        id: &str,
        scope: PresetCaptureScope,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let win_sz = self.current_windowed_size(window);
        if let Some(wb) = self.app.update_preset_from_current(id, scope, win_sz) {
            self.apply_workbench_changes(wb, None, cx);
            self.show_toast(
                loc.pick(
                    "已将当前状态更新至预设",
                    "Updated preset with current state",
                ),
                cx,
            );
        } else {
            self.show_toast(
                loc.pick(
                    "内置预设不可直接覆盖，请另存为新预设",
                    "Built-in presets cannot be overwritten; save as a new preset",
                ),
                cx,
            );
        }
    }

    pub(super) fn delete_custom_preset(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let win_sz = self.current_windowed_size(window);
        let Some(deleted) = self.app.delete_custom_preset(id, win_sz, Instant::now()) else {
            return;
        };
        if let Some(switched) = deleted.fallback_switch {
            for pid in &switched.cleared_sidebar_plugins {
                self.text_inputs.clear_plugin_sidebar_fields(pid);
            }
            for err in &switched.command_errors {
                log::warn!("preset player command failed: {err:#}");
                self.show_error_toast(super::strings::errors::player_action_error(loc, err), cx);
            }
            self.apply_plugin_outcome(switched.plugin_outcome, Some(window), cx);
            self.sync_favorite_scan_handle();
            self.ensure_filmstrip_thumbnails(cx);
            self.sync_view_timer(cx);
        }
        self.apply_workbench_changes(deleted.workbench, Some(window), cx);
        self.notify_ui(cx);
        self.show_toast(
            loc.pick("已删除自定义工作区预设", "Deleted custom workspace preset"),
            cx,
        );
    }

    pub(super) fn cycle_sort(&mut self, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
        let (next_by, next_ord, wb) = self.app.cycle_sort();
        if !self.catalog().is_favorite_scan_in_flight() {
            self.catalog_ui.favorite_scan = None;
        }
        self.ensure_filmstrip_thumbnails(cx);
        self.apply_workbench_changes(wb, None, cx);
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
        let prefix = match loc {
            UiLocale::ZhHans => "排序",
            UiLocale::En => "Sort",
        };
        self.show_toast(format!("{prefix} · {by_str} {ord_str}"), cx);
    }
}
