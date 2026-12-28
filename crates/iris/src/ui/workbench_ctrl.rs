//! GPUI workbench bridge: applies [`iris_app::WorkbenchDomainChanges`] onto
//! `ThemeTokens`, `ThemeFonts`, `rebind_keys`, `always_on_top`, and UI repaint
//! notifications, delegating all settings/theme/chrome-style logic to [`iris_app::AppModel`].

use crate::ui::strings::feedback;
use std::sync::Arc;
use std::time::Instant;

use gpui::{Context, RenderImage, Window};
use iris_app::{
    AppModel, GuardedPresetSwitchOutcome, MIN_WINDOW_SIZE, PresetSwitchOutcome,
    PresetSwitchRequest, WorkbenchDomainChanges, WorkbenchEnterOutcome, WorkbenchExitReason,
    WorkbenchSyncSnapshot,
};
use iris_core::catalog::SidebarMode;
use iris_core::library::{SortBy, SortOrder};
use iris_core::locale::UiLocale;
use iris_core::portable_import::PortableProfileFile;
use iris_core::preset::PresetCaptureScope;
use iris_core::settings::WindowFrame;

use super::WindowShell;
use super::actions::{app_menus, rebind_keys};
use super::state::{
    AppearanceView, BuiltinDialog, DirectoryPopup, SettingsTab, is_normal_window, settings_keys,
};
use super::strings::{presets as p_str, settings as s_str};
use super::window_manager::{PluginLifecycleBroadcast, WindowManager};
use crate::platform;
use crate::theme::{ActiveLocale, ThemeFonts, ThemeTokens};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AlwaysOnTopSyncAction {
    Noop,
    Apply(bool),
}

fn plan_native_always_on_top_sync(
    is_macos: bool,
    fullscreen: bool,
    pending_startup_fullscreen: bool,
    target: bool,
    current_native: bool,
) -> AlwaysOnTopSyncAction {
    if is_macos && (fullscreen || pending_startup_fullscreen) {
        return AlwaysOnTopSyncAction::Noop;
    }
    if target == current_native {
        AlwaysOnTopSyncAction::Noop
    } else {
        AlwaysOnTopSyncAction::Apply(target)
    }
}

/// Returns `(apply_first_pass, defer_until_after_peers)` for a companion window when
/// its owning player transitions `native_always_on_top`.
///
/// When a companion window (e.g. `SettingsWindow`) is currently active (`!player_active`),
/// it is deferred past inactive peers and the player so toggling Always-on-Top from inside
/// Settings never buries Settings underneath the player.
#[inline]
const fn plan_companion_always_on_top_order(
    companion_active: bool,
    player_active: bool,
) -> (bool, bool) {
    if companion_active && !player_active {
        (false, true)
    } else {
        (true, false)
    }
}

#[inline]
const fn should_reassert_player_topmost_last(pinned: bool, player_active: bool) -> bool {
    pinned && player_active
}

type DeferredAppOps = Vec<Box<dyn FnOnce(&mut gpui::App)>>;

fn apply_companion_topmost<V: gpui::Render>(
    handles: impl IntoIterator<Item = gpui::WindowHandle<V>>,
    pinned: bool,
    player_active: bool,
    mut apply: impl FnMut(&mut V, &Window, bool) + Copy + 'static,
    deferred: &mut DeferredAppOps,
    cx: &mut gpui::App,
) {
    let mut last = None;
    for h in handles {
        let defer_last = h
            .update(cx, |view, window, _| {
                let (first, defer) =
                    plan_companion_always_on_top_order(window.is_window_active(), player_active);
                if first {
                    apply(view, window, pinned);
                }
                defer
            })
            .unwrap_or(false);
        if defer_last {
            last = Some(h);
        }
    }
    if let Some(h) = last {
        deferred.push(Box::new(move |cx| {
            let _ = h.update(cx, |view, window, _| apply(view, window, pinned));
        }));
    }
}

fn reconcile_sidebar_visibility_state(
    visible: bool,
    sidebar_kb_active: &mut bool,
    source_tab_dropdown_open: &mut bool,
) {
    if !visible {
        *sidebar_kb_active = false;
        *source_tab_dropdown_open = false;
    }
}

/// A theme can supply static art. Decode only at theme sync, with strict PNG
/// limits before allocation. Never pass package bytes to a URL loader.
fn decode_theme_art(bytes: &[u8], max_side: u32) -> Option<Arc<RenderImage>> {
    if bytes.len() > 1 << 20 {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(max_side);
    limits.max_image_height = Some(max_side);
    limits.max_alloc = Some(16 << 20);
    let decoder =
        image::codecs::png::PngDecoder::with_limits(std::io::Cursor::new(bytes), limits).ok()?;
    if decoder.is_apng().ok()? {
        return None;
    }
    let mut bgra = image::DynamicImage::from_decoder(decoder)
        .ok()?
        .into_rgba8();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(bgra)])))
}

impl WindowShell {
    pub(super) fn sync_theme_tokens(&mut self, cx: &mut Context<Self>) {
        let (theme_id, active_plugin_theme, scale) = self.app.select_active_theme_with_identity();
        let plugin_theme = active_plugin_theme.as_ref().map(|active| &active.spec);
        self.refresh_cached_shell_config();
        let art = |path, max_side| {
            let active = active_plugin_theme.as_ref()?;
            let bytes = self.plugins().load_plugin_asset(
                &active.installation_id,
                active.content_digest,
                path,
            )?;
            decode_theme_art(&bytes, max_side)
        };
        let illustration = art("assets/theme/illustration.png", 768);
        let home = art("assets/theme/home.png", 1536);
        self.theme_illustration = illustration;
        self.theme_home_art = home;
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
            return;
        }
        let (scoped_ui, scoped_mono) = if let Some(active) = &active_plugin_theme {
            let loaded: Vec<(&str, std::sync::Arc<[u8]>)> = active
                .spec
                .fonts
                .iter()
                .filter_map(|(slot, asset_path)| {
                    Some((
                        slot.as_str(),
                        self.plugins().load_plugin_asset(
                            &active.installation_id,
                            active.content_digest,
                            asset_path,
                        )?,
                    ))
                })
                .collect();
            super::register_scoped_font_slots(
                cx,
                &active.plugin_id,
                active.content_digest,
                active.generation,
                loaded,
            )
        } else {
            (None, None)
        };
        let _ = crate::assets::set_theme_icon_overrides(plugin_theme.map(|p| &p.icons));
        let tokens = ThemeTokens::resolve_scaled(&theme_id, plugin_theme, scale);
        // Per-window scoped fonts stay strictly on `WindowShell` so sibling windows
        // and non-owning views can never observe another window/plugin's `irf-*` family.
        let window_fonts = ThemeFonts::resolve_with_scoped(
            &self.settings().ui_font,
            &self.settings().mono_font,
            plugin_theme,
            scoped_ui,
            scoped_mono,
        );
        self.window_theme_fonts = window_fonts;
        self.sync_custom_workbench_fonts(cx);
        let global_fonts = ThemeFonts::resolve(
            &self.settings().ui_font,
            &self.settings().mono_font,
            plugin_theme,
        );
        cx.set_global(tokens);
        cx.set_global(global_fonts);
    }

    /// Sibling windows and local changes use the same chrome and geometry rules.
    /// Saving settings and forwarding changes remain the originating window's job.
    fn apply_shell_changes(
        &mut self,
        changes: &WorkbenchDomainChanges,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if !changes.theme_changed && !changes.layout_changed {
            if let Some(size) = changes.window_resize {
                self.apply_preset_window_resize(size, window, cx);
            }
            return;
        }
        let previous = self.effective_shell_config();
        // `WorkbenchDomainChanges` are emitted after AppModel mutates settings, so asking
        // `sidebar_is_visible` here would already observe the new docked value.  Use the cached
        // shell snapshot for the old docked visibility while retaining the window-local floating
        // popup state.
        let sidebar_visible_before = self.app.active_custom_workbench().is_none()
            && !self.page_open()
            && ((!self.is_fullscreen() && previous.directory_open)
                || self.overlays.dir_popup.is_open());
        if changes.theme_changed {
            self.sync_theme_tokens(cx);
        } else {
            self.refresh_cached_shell_config();
        }
        self.cancel_edge_hover_dwell();
        if self.overlays.dir_popup.is_open()
            && (self.docked_sidebar_open()
                || !self.opens_sidebar_as_overlay()
                || (!self.is_fullscreen()
                    && !self.settings().windowed_edge_hover_sidebar
                    && self.overlays.dir_popup == DirectoryPopup::Hover))
        {
            self.overlays.dir_popup = DirectoryPopup::Hidden;
            if !self.sidebar_is_visible() {
                self.on_sidebar_hidden(window.as_deref_mut(), cx);
            }
        }
        self.sync_native_panels();
        let current = self.effective_shell_config();
        if self.playback_view().kind().is_none() || self.dock_is_flow_docked() {
            self.chrome.dock_revealed = false;
        } else if changes.theme_changed || previous.dock_style != current.dock_style {
            self.reveal_dock(cx);
        }
        self.reconcile_app_menu();
        if platform::IS_MACOS {
            self.on_player_window(window.as_deref_mut(), cx, |this, w, cx| {
                this.sync_macos_traffic_lights(w, cx);
            });
        }
        if self.titlebar_hover_poll_active() {
            self.arm_chrome_hide(cx);
        }
        if let Some(size) = changes.window_resize {
            self.apply_preset_window_resize(size, window.as_deref_mut(), cx);
        } else {
            let snap = current.frame == WindowFrame::Frameless
                && (previous.frame != current.frame
                    || (previous.directory_open
                        && !current.directory_open
                        && !self.sidebar_floats()));
            if previous.frame != current.frame
                || previous.directory_open != current.directory_open
                || previous.fit_window_to_video != current.fit_window_to_video
            {
                // Bind the request before deferring window access. The next load must
                // never inherit an earlier gesture, even if its dimensions arrive first.
                let generation = if snap {
                    self.frameless_video_generation()
                } else {
                    None
                };
                self.chrome.geometry.request_video_snap(generation);
            }
            if let Some(window) = window.as_deref_mut() {
                self.sync_window_fit(window, cx);
            } else {
                self.schedule_sync_window_fit(cx);
            }
        }
        self.sync_viewport_effects(cx);
        let sidebar_visible_after = self.sidebar_is_visible();
        if sidebar_visible_before != sidebar_visible_after {
            reconcile_sidebar_visibility_state(
                sidebar_visible_after,
                &mut self.catalog_ui.sidebar_kb_active,
                &mut self.catalog_ui.source_tab_dropdown_open,
            );
            if !sidebar_visible_after {
                self.clear_plugin_slider_drag();
            }
            if let Some(window) = window {
                self.reconcile_input_focus(window, cx);
            } else {
                self.chrome.pending_focus_reconcile = true;
            }
        }
    }

    pub(in crate::ui) fn is_native_always_on_top(&self) -> bool {
        self.native_always_on_top
    }

    /// Synchronizes OS always-on-top level against `always_on_top_target()` while
    /// respecting macOS fullscreen isolation (never floats an `NSWindow` inside a
    /// macOS fullscreen Space) and pending startup fullscreen / floating grace,
    /// keeping all live companion windows in the same Z-order band.
    pub(in crate::ui) fn sync_native_always_on_top(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let pending_grace = self.chrome.geometry.is_pending_startup_fullscreen()
            || self.macos_floating_grace_pending;
        if let AlwaysOnTopSyncAction::Apply(pinned) = plan_native_always_on_top_sync(
            platform::IS_MACOS,
            window.is_fullscreen(),
            pending_grace,
            self.always_on_top_target(),
            self.native_always_on_top,
        ) {
            self.native_always_on_top = pinned;
            platform::set_always_on_top(window, pinned);
            self.sync_companion_windows_always_on_top(pinned, window.is_window_active(), cx);
        }
    }

    /// Synchronizes OS always-on-top level for all live companion windows owned by this
    /// player (`SettingsWindow`, detached panels, and auxiliary workbench windows) so
    /// companion windows are never trapped underneath a pinned player window or left
    /// floating after the player unpins.
    pub(in crate::ui) fn sync_companion_windows_always_on_top(
        &self,
        pinned: bool,
        player_active: bool,
        cx: &mut Context<Self>,
    ) {
        let settings = self
            .settings_window
            .and_then(|h| h.downcast::<super::settings_window::SettingsWindow>());
        let panels = self.detached_windows(cx);
        let auxiliaries: Vec<_> = WindowManager::auxiliary_windows_for_parent(self.window_id, cx)
            .into_iter()
            .filter_map(|h| h.downcast::<super::workbench_view::AuxiliaryWorkbenchWindow>())
            .collect();
        if settings.is_none() && panels.is_empty() && auxiliaries.is_empty() {
            return;
        }
        let player_handle = self.window_handle;
        cx.defer(move |cx| {
            let mut deferred = Vec::new();
            apply_companion_topmost(
                settings,
                pinned,
                player_active,
                |v, w, p| v.apply_always_on_top(w, p, true),
                &mut deferred,
                cx,
            );
            apply_companion_topmost(
                panels,
                pinned,
                player_active,
                |v, w, p| v.apply_always_on_top(w, p, true),
                &mut deferred,
                cx,
            );
            apply_companion_topmost(
                auxiliaries,
                pinned,
                player_active,
                |v, w, p| v.apply_always_on_top(w, p, true),
                &mut deferred,
                cx,
            );
            for run in deferred {
                run(cx);
            }
            if should_reassert_player_topmost_last(pinned, player_active) {
                let _ = player_handle.update(cx, |_, window, _| {
                    platform::set_always_on_top(window, true);
                });
            }
        });
    }

    /// Applies pure headless [`WorkbenchDomainChanges`] onto GPUI globals, key bindings,
    /// platform window attributes, and notifies the window when changed.
    pub(in crate::ui) fn apply_workbench_changes(
        &mut self,
        changes: WorkbenchDomainChanges,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if changes.changed {
            WindowManager::sync_workbench(self, cx);
        }
        self.reconcile_shortcut_edits(changes.keymap_changed, cx);
        // Settings and detached panels edit the owning player's native shell.
        let mut window = window.filter(|w| self.is_player_window(w));
        self.sync_shortcut_bindings(&changes, cx);
        self.reconcile_temporary_speed_boost(changes.keymap_changed, cx);
        if changes.locale_changed {
            let loc = self.app.active_ui_locale();
            cx.set_global(ActiveLocale(loc));
        }
        if changes.always_on_top_changed.is_some() {
            self.on_player_window(window.as_deref_mut(), cx, |this, w, cx| {
                this.sync_native_always_on_top(w, cx);
            });
        }
        self.apply_shell_changes(&changes, window.as_deref_mut(), cx);
        self.sync_timeline_curve(cx);
        if changes.locale_changed
            || changes.theme_changed
            || changes.always_on_top_changed.is_some()
            || changes.layout_changed
        {
            self.broadcast_workspace_changed_now(window, cx);
        }
        if changes.deferred_save {
            self.schedule_deferred_memory_flush(cx);
        } else if !self.app.workbench().has_deferred_save() {
            self.memory_flush_task = None;
        }
        if changes.changed {
            self.sync_secondary_subtitle_titlebar_clearance(cx);
            self.notify_ui(cx);
        }
    }

    pub(in crate::ui) fn schedule_deferred_memory_flush(&mut self, cx: &mut Context<Self>) {
        const DEFERRED_MEMORY_FLUSH_DELAY: std::time::Duration =
            std::time::Duration::from_millis(350);
        self.memory_flush_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(DEFERRED_MEMORY_FLUSH_DELAY)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.memory_flush_task = None;
                this.flush_deferred_memory_save(cx);
            });
        }));
    }

    pub(in crate::ui) fn flush_deferred_memory_save(&mut self, cx: &mut Context<Self>) {
        self.memory_flush_task = None;
        if !self.app.workbench().has_deferred_save() {
            return;
        }
        let prev_pending = self.app.workbench().settings_save_pending();
        let prev_blocked = self.app.workbench().is_settings_write_blocked();
        let _ = self.app.workbench_mut().flush_deferred_save();
        WindowManager::sync_workbench(self, cx);
        if prev_pending != self.app.workbench().settings_save_pending()
            || prev_blocked != self.app.workbench().is_settings_write_blocked()
        {
            self.notify_ui(cx);
        }
    }

    /// Follow changes to applied font values without displacing pending edits.
    pub(super) fn with_font_sync<T>(&mut self, update: impl FnOnce(&mut AppModel) -> T) -> T {
        let clean = settings_keys::clean_font_fields(&self.text_inputs, self.app.settings());
        let result = update(&mut self.app);
        settings_keys::sync_font_fields(&mut self.text_inputs, self.app.settings(), clean);
        result
    }

    /// Applies a [`WorkbenchSyncSnapshot`] broadcast from a sibling window without writing
    /// to disk or re-broadcasting, keeping global preferences/themes/keymaps synchronized
    /// while preserving window-local layout/geometry/pin state.
    pub(super) fn apply_synced_workbench_snapshot(
        &mut self,
        snap: &WorkbenchSyncSnapshot,
        cx: &mut Context<Self>,
    ) {
        let was_private = self.settings().privacy_mode;
        let changes = self.with_font_sync(|app| app.apply_workbench_sync_snapshot(snap));
        self.apply_privacy_transition(was_private, cx);
        self.sync_shortcut_bindings(&changes, cx);
        self.reconcile_temporary_speed_boost(changes.keymap_changed, cx);
        self.reconcile_shortcut_edits(changes.keymap_changed, cx);
        if !self.app.workbench().has_deferred_save() {
            self.memory_flush_task = None;
        }
        if changes.locale_changed || changes.theme_changed || changes.layout_changed {
            // Native callbacks and plugins can trigger another edit. Run them
            // after the sender is released, using this window's latest settings.
            self.defer_on_player_window(cx, move |this, window, cx| {
                if !this.shutdown.is_done() {
                    this.apply_shell_changes(&changes, Some(window), cx);
                    this.broadcast_workspace_changed_now(Some(window), cx);
                    this.sync_secondary_subtitle_titlebar_clearance(cx);
                    this.notify_ui(cx);
                }
            });
        } else if changes.changed {
            self.sync_secondary_subtitle_titlebar_clearance(cx);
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
        let wb = self.app.workbench_mut().set_window_frame(next);
        self.apply_workbench_changes(wb, window, cx);
    }

    /// Both edges invalidate the local preview generation. Only the initiating
    /// window also clears the system's recent documents when entering privacy.
    pub(super) fn apply_privacy_transition(&mut self, was_private: bool, cx: &mut Context<Self>) {
        if was_private != self.settings().privacy_mode {
            self.stop_slideshow();
            // Paused media may not emit another position or track event.
            self.sync_now_playing(true, cx);
            self.clear_history_previews(cx);
        }
    }

    pub(super) fn clear_history_previews(&mut self, cx: &mut Context<Self>) {
        self.photo_transfer.clear();
        // Invalidate the pending local open with its decode. Otherwise its
        // prepared item can still commit through mpv and refill cleared history.
        self.app.clear_local_preview_load();
        self.photos.clear_history();
        self.sync_native_photo(cx);
        self.video_preview.clear_caches();
        self.timeline_curve.clear_peak_frames();
        self.timeline_curve.clear();
        self.sync_timeline_curve(cx);
        self.catalog_ui.playlist_selection.reset(None);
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
        let result = self.app.catalog_mut().clear_recent();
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
        let restore_wb_size = self
            .app
            .active_custom_workbench()
            .and_then(|wb| wb.pre_enter_normal_size);
        let had_custom_workbench = self.app.active_custom_workbench().is_some();
        self.close_all_overlays(Some(window), cx);
        self.overlays.focus = Default::default();
        self.trusted_modals.clear_all();
        self.workbench_assets = None;
        self.window_workbench_fonts = None;
        self.workbench_ui.reset_on_exit();
        self.active_mut().set_hidden_for_workbench(false);
        self.clear_plugin_slider_drag();
        self.catalog_ui.sidebar_kb_active = false;
        self.catalog_ui.source_tab_dropdown_open = false;
        self.clear_form_key_here(window, cx);
        settings_keys::clear_all(&mut self.text_inputs);
        self.focus.focus(window, cx);
        let outcome = self.app.reset_appearance(Instant::now());
        for pid in &outcome.cleared_sidebar_plugins {
            self.clear_plugin_sidebar_runtime(pid);
        }
        let cleared_ids = outcome.cleared_sidebar_plugins.clone();
        self.apply_plugin_outcome(outcome.plugin_outcome, Some(window), cx);
        self.apply_workbench_changes(outcome.workbench, Some(window), cx);
        if had_custom_workbench && let Some((w, h)) = restore_wb_size {
            self.restore_normal_window_size((w as f32, h as f32), Some(window), cx);
        }
        let wid = self.window_id;
        cx.defer(move |cx| {
            if had_custom_workbench {
                WindowManager::close_auxiliary_windows_for_parent(wid, cx);
            }
            WindowManager::broadcast_plugin_lifecycle(
                wid,
                PluginLifecycleBroadcast::ResetAppearance(cleared_ids),
                cx,
            );
        });
        self.notify_ui(cx);
        let loc = self.ui_locale();
        self.show_toast(feedback::graphite_restored(loc), cx);
    }

    fn normal_window_size_u32(&self, window: &Window) -> Option<(u32, u32)> {
        if !is_normal_window(window) {
            return None;
        }
        let b = window.bounds();
        let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
        if w.is_finite() && h.is_finite() && w >= MIN_WINDOW_SIZE.0 && h >= MIN_WINDOW_SIZE.1 {
            Some((w.round() as u32, h.round() as u32))
        } else {
            None
        }
    }

    /// Single source of truth for tearing down window-local custom workbench UI resources
    /// (assets, workbench-scoped trusted modals, scroll/decor/grid state, hidden native viewport,
    /// child auxiliary windows, menus, and cached shell config).
    pub(in crate::ui) fn teardown_custom_workbench_ui(
        &mut self,
        clear_all_workbench_modals: bool,
        restore_size: Option<(u32, u32)>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if clear_all_workbench_modals {
            self.trusted_modals.clear_workbench_scoped();
        } else {
            self.trusted_modals
                .remove_kind(super::workbench_view::TrustedModalKind::SubtitleTransfer);
        }
        self.workbench_assets = None;
        self.window_workbench_fonts = None;
        self.workbench_ui.reset_on_exit();
        self.active_mut().set_hidden_for_workbench(false);
        self.clear_plugin_slider_drag();
        self.overlays.close_menus();
        let wid = self.window_id;
        cx.defer(move |cx| WindowManager::close_auxiliary_windows_for_parent(wid, cx));

        self.refresh_cached_shell_config();
        self.reconcile_app_menu();
        if platform::IS_MACOS || restore_size.is_some() {
            self.on_player_window(window, cx, move |this, player_win, cx| {
                if platform::IS_MACOS {
                    this.sync_macos_traffic_lights(player_win, cx);
                }
                if let Some((w, h)) = restore_size {
                    this.restore_normal_window_size((w as f32, h as f32), Some(player_win), cx);
                }
            });
        }
        self.sync_view_timer(cx);
        self.sync_viewport_effects(cx);
    }

    fn enter_custom_workbench_inner(
        &mut self,
        plugin_id: &str,
        approved_prompt: Option<&iris_app::WorkbenchConsentPrompt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let normal_size = self
            .chrome
            .geometry
            .portrait_restore()
            .map(|r| (r.w.round() as u32, r.h.round() as u32))
            .or_else(|| self.normal_window_size_u32(window));
        let previous_id = self
            .app
            .active_custom_workbench()
            .map(|wb| wb.workbench_instance_id);
        match self
            .app
            .select_custom_workbench(plugin_id, normal_size, approved_prompt)
        {
            Ok(WorkbenchEnterOutcome::ConsentRequired(prompt)) => {
                self.overlays.close_menus();
                self.trusted_modals
                    .push(super::workbench_view::TrustedModal::WorkbenchConsent(
                        prompt,
                    ));
                self.reconcile_input_focus(window, cx);
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            Ok(WorkbenchEnterOutcome::Entered {
                initial_size,
                frame_override,
                closed_auxiliary,
                ..
            }) => {
                self.restore_portrait_window(window, cx);
                let next_pre_enter_normal_size = self
                    .app
                    .active_custom_workbench()
                    .and_then(|wb| wb.pre_enter_normal_size);
                // Reset any previous workbench's UI state (A -> B switch) and sidebar-hosted
                // interactions before the sidebar unmounts.
                self.workbench_ui.reset_on_exit();
                self.workbench_ui.last_pre_enter_normal_size = next_pre_enter_normal_size;
                self.trusted_modals
                    .remove_kind(super::workbench_view::TrustedModalKind::WorkbenchConsent);
                self.trusted_modals
                    .remove_kind(super::workbench_view::TrustedModalKind::SubtitleTransfer);
                self.active_mut().set_hidden_for_workbench(false);
                self.close_all_overlays(Some(window), cx);
                self.on_sidebar_hidden(Some(window), cx);
                if let Some(previous_id) = previous_id
                    && !closed_auxiliary.is_empty()
                {
                    let wid = self.window_id;
                    cx.defer(move |cx| {
                        for target_id in closed_auxiliary {
                            WindowManager::close_auxiliary_window(wid, previous_id, &target_id, cx);
                        }
                    });
                }
                self.sync_custom_workbench_assets(cx);
                // Window-local shell refresh only: NEVER mutate settings.window_frame
                // and NEVER call `WindowManager::sync_workbench`.
                self.refresh_cached_shell_config();
                self.reconcile_app_menu();
                if platform::IS_MACOS {
                    self.sync_macos_traffic_lights(window, cx);
                }
                if frame_override.is_some() && self.titlebar_hover_poll_active() {
                    self.arm_chrome_hide(cx);
                }
                if let Some((w, h)) = initial_size
                    && is_normal_window(window)
                {
                    let min_w = iris_api::workbench_view::WORKBENCH_MIN_WIDTH as f32;
                    let min_h = iris_api::workbench_view::WORKBENCH_MIN_HEIGHT as f32;
                    self.apply_window_resize_with_min(
                        ((w as f32).max(min_w), (h as f32).max(min_h)),
                        (min_w, min_h),
                        Some(window),
                        cx,
                    );
                }
                self.sync_view_timer(cx);
                self.sync_viewport_effects(cx);
                self.reconcile_input_focus(window, cx);
                self.notify_ui(cx);
            }
            Err(message) => {
                self.show_error_toast(message, cx);
                self.notify_ui(cx);
            }
        }
    }

    /// Switches THIS window into `plugin_id`'s custom workbench, prompting for host-derived
    /// consent on first entry and applying window-local frame override & one-shot initial size.
    pub(in crate::ui) fn open_custom_workbench_from_ui(
        &mut self,
        plugin_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enter_custom_workbench_inner(plugin_id, None, window, cx);
    }

    /// Approves the pending custom workbench consent modal and enters the custom workbench.
    pub(in crate::ui) fn confirm_custom_workbench_consent(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.trusted_modals.take_workbench_consent() else {
            return;
        };
        self.enter_custom_workbench_inner(&prompt.plugin_id, Some(&prompt), window, cx);
    }

    /// Dismisses the pending custom workbench consent modal without entering the workbench.
    pub(in crate::ui) fn cancel_custom_workbench_consent(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.trusted_modals.take_workbench_consent().is_some() {
            self.reconcile_input_focus(window, cx);
            self.notify_ui(cx);
        }
    }

    /// Exits THIS window's custom workbench back to the default host UI, closing child
    /// auxiliary windows, releasing scoped workbench assets, and restoring `pre_enter_normal_size`
    /// with zero mutation to sibling windows or shared settings.
    pub(in crate::ui) fn exit_custom_workbench_from_ui(
        &mut self,
        reason: WorkbenchExitReason,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let outcome = self.app.exit_custom_workbench(reason);
        let restore_size = outcome.as_ref().and_then(|o| o.restore_normal_size);
        self.sync_theme_tokens(cx);
        self.teardown_custom_workbench_ui(true, restore_size, Some(window), cx);
        if let Some(notice) = outcome.and_then(|o| o.fault_notice) {
            self.show_error_toast(notice, cx);
        }
        self.reconcile_input_focus(window, cx);
        self.notify_ui(cx);
    }

    /// Cleanly relaunches Iris into normal mode from Safe Mode.
    pub(in crate::ui) fn relaunch_normal_action(&mut self, cx: &mut Context<Self>) {
        cx.defer(WindowManager::relaunch_normal_from_safe_mode);
    }

    pub(super) fn set_sidebar_mode(&mut self, mode: SidebarMode, cx: &mut Context<Self>) {
        if mode != SidebarMode::Browse {
            self.cancel_player_inline_form(None, cx);
            self.clear_plugin_slider_drag();
        }
        self.cancel_edge_hover_dwell();
        self.app.catalog_mut().set_sidebar_mode(mode);
        if !self.opens_sidebar_as_overlay() {
            self.overlays.dir_popup = DirectoryPopup::Hidden;
            if let Some(wb) = self.app.workbench_mut().set_docked_directory_open(true) {
                self.apply_workbench_changes(wb, None, cx);
            }
        } else {
            self.overlays.dir_popup = DirectoryPopup::Manual;
            self.wake_cursor(cx);
        }
        self.focus_native_panel(mode, cx);
        self.sync_view_timer(cx);
        self.broadcast_workspace_changed_now(None, cx);
        self.notify_ui(cx);
    }

    pub(super) fn cycle_sort(&mut self, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
        let (next_sort, wb) = self.app.cycle_sort();
        self.catalog_ui.dir_focus = None;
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
        if let Some(r) = self.chrome.geometry.portrait_restore() {
            return Some((r.w, r.h));
        }
        if let Some(w) = window
            && w.window_handle().window_id() == self.window_handle.window_id()
            && is_normal_window(w)
        {
            let b = w.bounds();
            let (width, height) = (f32::from(b.size.width), f32::from(b.size.height));
            if width.is_finite()
                && height.is_finite()
                && width >= MIN_WINDOW_SIZE.0
                && height >= MIN_WINDOW_SIZE.1
            {
                return Some((width, height));
            }
        }
        self.chrome.geometry.last_window_size()
    }

    pub(in crate::ui) fn apply_preset_switch_outcome(
        &mut self,
        outcome: PresetSwitchOutcome,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
        toast: Option<String>,
    ) {
        // Completing a deferred source browse also returns a switch outcome.
        // It does not supersede a user's unrelated, still pending switch.
        if !self.app.has_pending_preset_switch() {
            self.trusted_modals
                .remove_kind(super::workbench_view::TrustedModalKind::PresetStreamGuard);
        }
        self.overlays.close_menus();
        if self.is_portrait_window() {
            let Some(w) = window
                .as_deref()
                .filter(|w| w.window_handle() == self.window_handle)
            else {
                self.defer_on_player_window(cx, move |this, w, cx| {
                    this.apply_preset_switch_outcome(outcome, Some(w), cx, toast);
                });
                return;
            };
            self.restore_portrait_window(w, cx);
        }
        if self.app.active_custom_workbench().is_none()
            && (self.workbench_assets.is_some()
                || self.active().is_hidden_for_workbench()
                || self.workbench_ui.last_pre_enter_normal_size.is_some()
                || self.workbench_ui.entry_menu.is_some())
        {
            self.teardown_custom_workbench_ui(false, None, window.as_deref_mut(), cx);
        }
        for pid in &outcome.cleared_sidebar_plugins {
            self.clear_plugin_sidebar_runtime(pid);
        }
        for err in &outcome.command_errors {
            log::warn!("preset playback command failed: {err:#}");
        }
        self.apply_plugin_outcome(outcome.plugin_outcome, window.as_deref_mut(), cx);
        self.apply_workbench_changes(outcome.workbench, window.as_deref_mut(), cx);
        if let Some(stops) = outcome.peer_stops {
            let source = self.window_id;
            cx.defer(move |cx| {
                WindowManager::broadcast_plugin_lifecycle(
                    source,
                    PluginLifecycleBroadcast::PresetDisabled(stops),
                    cx,
                );
            });
        }
        if !self.sidebar_is_visible() {
            self.catalog_ui.sidebar_kb_active = false;
        } else if self.catalog_ui.sidebar_kb_active {
            self.sync_sidebar_kb_cursor(cx);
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

    pub(in crate::ui) fn request_preset_change(
        &mut self,
        request: PresetSwitchRequest,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.trusted_modals
            .remove_kind(super::workbench_view::TrustedModalKind::PresetStreamGuard);
        let size = self.current_window_size_for_preset(window.as_deref());
        let peers = WindowManager::peer_preset_streams(self.window_id, cx);
        let result = self.with_font_sync(|app| {
            app.try_switch_preset_guarded(&request, size, &peers, Instant::now())
        });
        if matches!(request, PresetSwitchRequest::Save { .. })
            && let Some(w) = window.as_deref_mut()
        {
            if result.is_err() {
                self.overlays.dialog_error = Some(self.preset_save_error_message().into());
                self.notify_ui(cx);
                return;
            }
            self.close_builtin_dialog(w, cx);
        }
        self.finish_preset_request(&request, result, window, cx);
    }

    fn finish_preset_request(
        &mut self,
        request: &PresetSwitchRequest,
        result: Result<GuardedPresetSwitchOutcome, String>,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        use GuardedPresetSwitchOutcome as Outcome;
        let loc = self.ui_locale();
        match result {
            Ok(Outcome::Unavailable) | Err(_) => {
                if let Some(window) = window {
                    self.reconcile_input_focus(window, cx);
                }
                let message = if result.is_err() {
                    self.preset_save_error_message()
                } else {
                    p_str::switch_invalidated(loc)
                };
                self.show_error_toast(message, cx);
                self.notify_ui(cx);
            }
            Ok(Outcome::NeedsConfirmation(prompt)) => {
                self.overlays.close_menus();
                self.trusted_modals
                    .push(super::workbench_view::TrustedModal::PresetStreamGuard(
                        prompt,
                    ));
                let from_companion = window.as_deref().is_some_and(|w| !self.is_player_window(w));
                let settings_handle = self.settings_window;
                self.on_player_window(window, cx, move |this, player_win, cx| {
                    if from_companion
                        || (settings_handle.is_some() && cx.active_window() == settings_handle)
                    {
                        player_win.activate_window();
                    }
                    this.reconcile_input_focus(player_win, cx);
                });
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            Ok(Outcome::Switched(outcome)) => {
                if matches!(
                    request,
                    PresetSwitchRequest::Save { .. } | PresetSwitchRequest::Duplicate { .. }
                ) {
                    WindowManager::profile_imports(cx).saved(&[PortableProfileFile::Presets]);
                }
                let name = &outcome.active_preset_name;
                let toast = match request {
                    PresetSwitchRequest::Reapply => p_str::reapplied_toast(loc, name),
                    PresetSwitchRequest::Save { .. } => p_str::saved_toast(loc, name),
                    PresetSwitchRequest::Duplicate { .. } => p_str::duplicated_toast(loc, name),
                    _ => p_str::switched_toast(loc, name),
                };
                self.apply_preset_switch_outcome(*outcome, window, cx, Some(toast));
            }
            Ok(Outcome::Deleted(outcome)) => {
                // Deleting an unbound preset leaves keymap.json untouched. The
                // deletion result reports only a successfully removed binding.
                WindowManager::profile_imports(cx).saved(if outcome.workbench.keymap_changed {
                    &[PortableProfileFile::Presets, PortableProfileFile::Keymap]
                } else {
                    &[PortableProfileFile::Presets]
                });
                self.apply_workbench_changes(outcome.workbench, window.as_deref_mut(), cx);
                if let Some(fallback) = outcome.fallback_switch {
                    self.apply_preset_switch_outcome(fallback, window, cx, None);
                }
                self.show_toast(p_str::deleted_toast(loc, &outcome.deleted_name), cx);
                self.notify_ui(cx);
            }
        }
    }

    pub(in crate::ui) fn activate_preset(
        &mut self,
        id: &str,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.request_preset_change(PresetSwitchRequest::Activate(id.to_owned()), window, cx);
    }

    pub(in crate::ui) fn confirm_preset_stream_guard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.trusted_modals.take_preset_stream_guard() else {
            return;
        };
        let size = self.current_window_size_for_preset(Some(window));
        let peers = WindowManager::peer_preset_streams(self.window_id, cx);
        let result = self
            .with_font_sync(|app| app.confirm_preset_switch(&prompt, size, &peers, Instant::now()));
        self.finish_preset_request(&prompt.request, result, Some(window), cx);
    }

    pub(in crate::ui) fn cancel_preset_stream_guard(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(prompt) = self.trusted_modals.take_preset_stream_guard() {
            self.app.cancel_preset_switch(&prompt);
            self.reconcile_input_focus(window, cx);
            self.notify_ui(cx);
        }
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
        self.request_preset_change(PresetSwitchRequest::Reapply, window, cx);
    }

    pub(in crate::ui) fn preset_save_error_message(&self) -> &'static str {
        let loc = self.ui_locale();
        if self.app.workbench().is_presets_write_blocked() {
            p_str::write_blocked_error(loc)
        } else {
            p_str::save_preset_failed_error(loc)
        }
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
                WindowManager::profile_imports(cx).saved(&[PortableProfileFile::Presets]);
                self.apply_workbench_changes(wb, None, cx);
                self.show_toast(p_str::updated_toast(loc, &existing.name), cx);
            }
            Ok(None) => {}
            Err(_) => {
                self.show_error_toast(self.preset_save_error_message(), cx);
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
        self.request_preset_change(
            PresetSwitchRequest::Duplicate {
                source_id: source_id.to_owned(),
                name: p_str::duplicate_copy_name(loc, &src_name),
            },
            window,
            cx,
        );
    }

    pub(in crate::ui) fn delete_custom_preset(
        &mut self,
        id: &str,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.request_preset_change(PresetSwitchRequest::Delete(id.to_owned()), window, cx);
    }

    fn sync_shortcut_bindings(&self, changes: &WorkbenchDomainChanges, cx: &mut Context<Self>) {
        if changes.keymap_changed || changes.locale_changed {
            if WindowManager::is_keymap_owner(self.window_id, cx) {
                self.install_window_bindings(cx);
            }
        } else if changes.layout_changed || changes.theme_changed {
            self.refresh_dynamic_bindings(cx);
        }
    }

    fn install_window_bindings(&self, cx: &mut Context<Self>) {
        rebind_keys(cx, &self.live_keymap());
        cx.set_menus(app_menus(self.ui_locale()));
        platform::mark_app_menus_dirty();
    }

    pub(super) fn refresh_dynamic_bindings(&self, cx: &mut Context<Self>) {
        // Conflicting saved targets can both be absent from the resolved
        // bindings until the foreground window filters unavailable commands.
        if WindowManager::is_keymap_owner(self.window_id, cx)
            && self.keymap().dynamic_targets().next().is_some()
        {
            self.install_window_bindings(cx);
        }
    }

    pub(in crate::ui) fn reconcile_plugin_presets(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.reconcile_shortcut_edits(false, cx);
        self.refresh_dynamic_bindings(cx);
        let win_size = self.current_window_size_for_preset(window.as_deref());
        let Some(outcome) =
            self.with_font_sync(|app| app.reconcile_plugin_presets(win_size, Instant::now()))
        else {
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
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AlwaysOnTopSyncAction, plan_companion_always_on_top_order, plan_native_always_on_top_sync,
        reconcile_sidebar_visibility_state, should_reassert_player_topmost_last,
    };

    #[test]
    fn theme_art_requires_a_bounded_static_png() {
        use super::decode_theme_art;
        let decode = |bytes: &[u8]| decode_theme_art(bytes, 768);
        let png = |width, height| {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbaImage::new(width, height)
                .write_to(&mut out, image::ImageFormat::Png)
                .unwrap();
            out.into_inner()
        };
        let valid = png(400, 400);
        assert!(decode(&valid).is_some());
        assert!(decode(&valid[..40]).is_none());
        assert!(decode(&png(769, 1)).is_none());
        assert!(decode(&png(1, 769)).is_none());
        assert!(decode_theme_art(&png(1536, 1536), 1536).is_some());
        assert!(decode_theme_art(&png(1537, 1), 1536).is_none());
        assert!(decode(b"<svg></svg>").is_none());
        let mut oversized = valid;
        oversized.resize((1 << 20) + 1, 0);
        assert!(decode(&oversized).is_none());
    }

    #[test]
    fn hidden_sidebar_releases_keyboard_and_dropdown_state() {
        let mut kb = true;
        let mut dropdown = true;
        reconcile_sidebar_visibility_state(false, &mut kb, &mut dropdown);
        assert!(!kb);
        assert!(!dropdown);

        kb = true;
        dropdown = true;
        reconcile_sidebar_visibility_state(true, &mut kb, &mut dropdown);
        assert!(kb);
        assert!(dropdown);
    }

    #[test]
    fn native_always_on_top_sync_blocks_macos_fullscreen_and_skips_matching_state() {
        // macOS fullscreen or pending startup fullscreen must never pin the fullscreen NSWindow.
        assert_eq!(
            plan_native_always_on_top_sync(true, true, false, true, false),
            AlwaysOnTopSyncAction::Noop
        );
        assert_eq!(
            plan_native_always_on_top_sync(true, false, true, true, false),
            AlwaysOnTopSyncAction::Noop
        );
        // Windowed macOS and Windows apply whenever target diverges from current_native.
        assert_eq!(
            plan_native_always_on_top_sync(true, false, false, true, false),
            AlwaysOnTopSyncAction::Apply(true)
        );
        assert_eq!(
            plan_native_always_on_top_sync(false, true, false, true, false),
            AlwaysOnTopSyncAction::Apply(true)
        );
        assert_eq!(
            plan_native_always_on_top_sync(false, false, false, true, true),
            AlwaysOnTopSyncAction::Noop
        );
    }

    #[test]
    fn companion_always_on_top_ordering_preserves_whichever_window_is_active() {
        // Toggling Always-on-Top inside Settings (`companion_active && !player_active`) defers
        // Settings to the final pass so it stays above the newly pinned player window.
        assert_eq!(
            plan_companion_always_on_top_order(true, false),
            (false, true)
        );
        assert_eq!(
            plan_companion_always_on_top_order(false, false),
            (true, false)
        );
        assert!(!should_reassert_player_topmost_last(true, false));

        // Clicking Pin on the active player (`player_active`) updates companions first and
        // reasserts the player last so the player remains in front until a companion is clicked.
        assert_eq!(
            plan_companion_always_on_top_order(false, true),
            (true, false)
        );
        assert_eq!(
            plan_companion_always_on_top_order(true, true),
            (true, false)
        );
        assert!(should_reassert_player_topmost_last(true, true));
        assert!(!should_reassert_player_topmost_last(false, true));
    }
}
