//! Cross-controller workbench coordination on [`super::AppModel`]: single-source-of-truth
//! `Theme × WindowFrame × DockStyle`, explicit `UiTheme` permission enforcement, sidebar visibility
//! contract, `ResetAppearance`, backup import/export, and settings synced to playback/updater.
//! Single-controller workbench mutations live on [`crate::workbench::WorkbenchController`]
//! via [`AppModel::workbench_mut`].

use std::fmt;
use std::time::Instant;

use iris_api::v2::ErrorCode;
use iris_api::{DockMode, TitlebarMode, UiThemeSpec};
use iris_core::backup::{BackupError, BackupSelection};
use iris_core::catalog::SidebarMode;
use iris_core::player::Command;
use iris_core::settings::{
    AutoUpdateMode, DockStyle, FitWindowToVideoPreference, Hwdec, OnEof, OsdAnchor, Settings,
    SubLang, WindowFrame,
};

use super::AppModel;
use crate::playback::{PlaybackActionOutcome, SessionPort};
use crate::plugins::{
    PluginBatchOutcome, PluginThemeOption, PluginThemeStatus, theme_suggested_layout,
};
use crate::workbench::{BackupImportOutcome, WorkbenchDomainChanges};

/// Structured error returned when selecting a UI theme is rejected by plugin permissions or validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeSelectError {
    pub code: ErrorCode,
    pub message: String,
}

impl fmt::Display for ThemeSelectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ThemeSelectError {}

/// Single authoritative window-shell configuration. Structure (frame, dock form, fit-to-video)
/// comes only from user settings (directly or via a workspace preset); the active plugin theme
/// contributes appearance only (`hide_dividers`, dock margin and capsule width).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EffectiveShellConfig {
    pub frame: WindowFrame,
    pub dock_style: DockStyle,
    pub titlebar: TitlebarMode,
    pub dock: DockMode,
    pub hide_dividers: bool,
    pub viewport_drag_window: bool,
    pub fit_window_to_video: bool,
    /// Floating dock max width: `Some(0.0)` = full-width, `Some(420.0..=1600.0)` = custom cap, `None` = default.
    pub floating_dock_max_width: Option<f32>,
    /// Outer margin around floating/hover dock clamped to `0.0..=48.0`.
    pub dock_margin: Option<f32>,
}

impl EffectiveShellConfig {
    /// Returns the shell layout for a frame + dock pair with no theme appearance applied.
    pub const fn preset(frame: WindowFrame, dock_style: DockStyle) -> Self {
        let frameless = matches!(frame, WindowFrame::Frameless);
        Self {
            frame,
            dock_style,
            titlebar: if frameless {
                TitlebarMode::Hidden
            } else {
                TitlebarMode::Docked
            },
            dock: match dock_style {
                DockStyle::Floating => DockMode::FloatingAutoHide,
                DockStyle::Standard | DockStyle::DualRow => DockMode::BottomHover,
            },
            hide_dividers: frameless,
            viewport_drag_window: frameless,
            fit_window_to_video: false,
            floating_dock_max_width: None,
            dock_margin: None,
        }
    }

    /// Resolves the shell from user settings plus the active theme's appearance hints.
    /// Theme structure fields (`preferred_chrome_style`, `shell.titlebar` / `dock` /
    /// `sidebar_entries` / `viewport_drag_window` / `fit_window_to_video` / `sidebar_width`) are
    /// ignored here; see [`crate::theme_suggested_layout`].
    pub fn resolve(settings: &Settings, theme: Option<&UiThemeSpec>) -> Self {
        Self::resolve_from_hints(settings, theme.and_then(|t| t.shell.as_ref()))
    }

    pub(crate) fn resolve_from_hints(
        settings: &Settings,
        shell: Option<&iris_api::UiShellSpec>,
    ) -> Self {
        let mut cfg = Self::preset(settings.window_frame, settings.dock_style);
        cfg.fit_window_to_video = settings.fit_window_to_video == FitWindowToVideoPreference::On;
        if let Some(shell) = shell {
            if let Some(hide_dividers) = shell.hide_dividers {
                cfg.hide_dividers = hide_dividers;
            }
            cfg.floating_dock_max_width = shell
                .floating_dock_max_width
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|v| {
                    if v == 0.0 {
                        0.0
                    } else {
                        v.clamp(420.0, 1600.0)
                    }
                });
            cfg.dock_margin = shell
                .dock_margin
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(0.0, 48.0));
        }
        cfg
    }

    /// Sidebar view entries move into the sidebar when the titlebar that normally holds them is hidden.
    pub const fn shows_sidebar_entries(&self) -> bool {
        matches!(self.titlebar, TitlebarMode::Hidden)
    }

    /// Returns `true` when the playback dock should keep its 2-row (`DualRow`) layout while visible.
    pub const fn dock_is_dual_row(&self) -> bool {
        matches!(self.dock_style, DockStyle::DualRow)
    }

    /// Returns `true` when the bottom playback/status dock reveals on hover as a zero-height overlay.
    pub const fn dock_is_hover_overlay(&self) -> bool {
        matches!(
            self.dock,
            DockMode::BottomHover | DockMode::FloatingAutoHide
        )
    }
}

/// Combined outcome of the `ResetAppearance` emergency shortcut (`⌘⌥⇧R` / `Ctrl+Alt+Shift+R`).
#[derive(Debug)]
pub struct ResetAppearanceOutcome {
    pub cleared_sidebar_plugins: Vec<String>,
    pub plugin_outcome: PluginBatchOutcome,
    pub workbench: WorkbenchDomainChanges,
}

impl<S> AppModel<S> {
    /// Returns the currently active plugin theme specification, if a granted & enabled plugin
    /// theme is selected and active.
    pub fn active_plugin_theme(&self) -> Option<UiThemeSpec> {
        self.plugins.active_theme()
    }

    /// Returns the display name of the active plugin theme when one is currently active.
    pub fn active_plugin_theme_name(&self) -> Option<String> {
        self.plugins
            .active_theme_display_name(&self.workbench.settings.theme_id)
    }

    /// Window layout the active plugin theme recommends, if it declares one. Shown as a
    /// suggestion only; themes never change the window structure.
    pub fn theme_suggested_layout(&self) -> Option<(WindowFrame, DockStyle)> {
        let summary = self.plugins.active_theme_summary()?;
        theme_suggested_layout(summary.preferred_chrome_style, summary.shell.as_ref())
    }

    /// Single authoritative resolution of the active window shell configuration.
    pub fn effective_shell_config(&self) -> EffectiveShellConfig {
        EffectiveShellConfig::resolve_from_hints(
            &self.workbench.settings,
            self.plugins
                .active_theme_summary()
                .and_then(|t| t.shell.as_ref()),
        )
    }

    /// Updates persisted `settings.fit_window_to_video` cleanly.
    pub fn set_fit_window_to_video(
        &mut self,
        pref: FitWindowToVideoPreference,
    ) -> WorkbenchDomainChanges {
        self.workbench.set_fit_window_to_video(pref)
    }

    /// Returns the active OSD anchor directly from user settings (single source of truth).
    pub fn effective_osd_anchor(&self) -> OsdAnchor {
        self.workbench.settings.osd_anchor
    }

    /// Updates persisted `settings.window_frame`.
    pub fn set_window_frame(&mut self, frame: WindowFrame) -> WorkbenchDomainChanges {
        self.workbench.set_window_frame(frame)
    }

    /// Updates persisted `settings.dock_style`.
    pub fn set_dock_style(&mut self, style: DockStyle) -> WorkbenchDomainChanges {
        self.workbench.set_dock_style(style)
    }

    /// Atomically updates persisted `settings.window_frame` and `settings.dock_style`.
    pub fn set_window_layout(
        &mut self,
        frame: WindowFrame,
        style: DockStyle,
    ) -> WorkbenchDomainChanges {
        self.workbench.set_window_layout(frame, style)
    }

    /// Validates and selects `theme_id` (built-in or `"plugin:<id>"`).
    ///
    /// Propagates `Err(ThemeSelectError { code: ErrorCode::Denied, .. })` when a plugin lacks
    /// `Capability::UiTheme`, rejecting the switch while preserving the previous `theme_id`.
    pub fn set_theme_id(
        &mut self,
        theme_id: &str,
    ) -> Result<WorkbenchDomainChanges, ThemeSelectError> {
        let clean = theme_id.trim();
        let next = if clean.is_empty() { "graphite" } else { clean };
        self.plugins
            .select_theme(next)
            .map_err(|code| ThemeSelectError {
                code,
                message: crate::i18n::theme_select_error_label(self.active_locale, code),
            })?;
        Ok(self.workbench.set_theme_id(next))
    }

    /// Synchronizes the active plugin theme with `settings.theme_id` and returns
    /// `(theme_id, plugin_theme_spec, ui_size)` for resolving UI `ThemeTokens`.
    ///
    /// If a persisted `"plugin:<id>"` theme is rejected by permissions or validation, falls back
    /// cleanly to `"graphite"` instead of silently swallowing the error.
    pub fn select_active_theme(
        &mut self,
    ) -> (String, Option<UiThemeSpec>, iris_core::settings::UiSize) {
        let theme_id = self.workbench.settings.theme_id.clone();
        let plugin_theme = match self.plugins.select_theme(&theme_id) {
            Ok(spec) => spec,
            Err(err) => {
                log::warn!(
                    "active theme `{theme_id}` rejected by plugin host ({err:?}); falling back"
                );
                if self
                    .workbench
                    .preset_rt
                    .owns_theme(&self.workbench.settings)
                {
                    let base = self.workbench.baseline_settings().theme_id.clone();
                    if base != theme_id
                        && let Ok(base_spec) = self.plugins.select_theme(&base)
                    {
                        self.workbench.fallback_rejected_preset_theme(&base);
                        base_spec
                    } else {
                        let _ = self.plugins.select_theme("graphite");
                        self.workbench.fallback_rejected_preset_theme("graphite");
                        None
                    }
                } else {
                    let _ = self.plugins.select_theme("graphite");
                    let _ = self.workbench.set_theme_id("graphite");
                    None
                }
            }
        };
        (
            self.workbench.settings.theme_id.clone(),
            plugin_theme,
            self.workbench.settings.ui_size,
        )
    }

    /// Lists enabled plugins that BOTH declare a theme AND hold an active `Capability::UiTheme` grant.
    pub fn selectable_plugin_themes(&self) -> Vec<PluginThemeOption> {
        self.plugins.selectable_plugin_themes()
    }

    /// Returns the explicit theme grant/activation status of `plugin_id`.
    pub fn plugin_theme_status(&self, plugin_id: &str) -> PluginThemeStatus {
        self.plugins
            .plugin_theme_status(plugin_id, &self.workbench.settings.theme_id)
    }

    pub fn write_blocked_configs(&self) -> Vec<&'static str> {
        let mut blocked = self.workbench.write_blocked_configs();
        if self.catalog.locations().is_write_blocked() {
            blocked.push("locations.json");
        }
        if self.catalog.is_queue_write_blocked() {
            blocked.push("queue.json");
        }
        if self.catalog.store().is_records_write_blocked() {
            blocked.push("records.tsv");
        }
        if self.catalog.store().is_recent_write_blocked() {
            blocked.push("recent.tsv");
        }
        blocked
    }

    /// Exports selected user configuration sections into a portable UTF-8 JSON backup bundle.
    pub fn export_profile_bundle_json(
        &self,
        app_version: &str,
        selection: BackupSelection,
    ) -> Result<String, BackupError> {
        self.workbench
            .export_profile_bundle_json(app_version, selection, self.catalog.bookmarks())
    }

    /// The plugin whose active preset took the whole sidebar (`layout.exclusive_sidebar`).
    /// While set, only that plugin's panel, toolbar buttons and status badges are shown.
    pub fn exclusive_sidebar_plugin(&self) -> Option<&str> {
        let plugin_id =
            iris_core::preset::parse_plugin_preset_id(&self.workbench.settings.active_preset)?;
        self.plugins
            .preset_claims_sidebar(plugin_id)
            .then_some(plugin_id)
    }

    /// Whether `plugin_id`'s panel, toolbar buttons and status badges are shown right now.
    pub fn plugin_surface_visible(&self, plugin_id: &str) -> bool {
        self.exclusive_sidebar_plugin()
            .is_none_or(|owner| owner == plugin_id)
    }

    /// The sidebar page on screen. An exclusive plugin preset keeps both pages; it only
    /// locks the root of `Browse` to its plugin.
    pub fn sidebar_mode(&self) -> SidebarMode {
        self.catalog.sidebar_mode()
    }

    pub fn set_sidebar_mode(&mut self, mode: SidebarMode) {
        self.catalog.set_sidebar_mode(mode);
    }

    pub fn cycle_sidebar_mode(&mut self) -> SidebarMode {
        self.catalog.cycle_sidebar_mode()
    }

    /// True when media is currently loaded or loading in this window.
    pub fn has_active_media(&self) -> bool
    where
        S: SessionPort,
    {
        self.playback.pending_path().is_some()
            || self.playback.session().current().is_some()
            || self.playback.session().current_media_uri().is_some()
    }

    /// Applies the default sidebar page rule when opening the sidebar without an explicit
    /// user or preset page choice: `Playlist` when media is loaded/loading, else `Browse`.
    pub fn apply_default_sidebar_mode_on_open(&mut self) -> SidebarMode
    where
        S: SessionPort,
    {
        let has_media = self.has_active_media();
        self.catalog.apply_default_sidebar_mode_on_open(has_media)
    }

    pub fn set_auto_update_mode(
        &mut self,
        mode: AutoUpdateMode,
        now: Instant,
    ) -> Option<WorkbenchDomainChanges> {
        let mut changes = self.workbench.set_auto_update_mode(mode);
        match mode {
            AutoUpdateMode::AutoDownload => {
                if changes.is_some() && !self.updater.download_available() {
                    let _ = self.updater.check_for_updates(false, mode, now);
                }
            }
            AutoUpdateMode::NotifyOnly => {
                if changes.is_some() {
                    let _ = self.updater.check_for_updates(false, mode, now);
                }
            }
            AutoUpdateMode::Off => {
                if self.updater.cancel_and_reset() && changes.is_none() {
                    changes = Some(WorkbenchDomainChanges::changed());
                }
            }
        }
        changes
    }
}

impl<S: SessionPort> AppModel<S> {
    /// Identifies the privacy interval of an asynchronous file picker or import.
    pub fn privacy_epoch(&self) -> u64 {
        self.privacy_epoch
    }

    pub(super) fn sync_privacy(&mut self) {
        if self
            .catalog
            .sync_queue_privacy(self.workbench.settings.privacy_mode)
        {
            self.privacy_epoch = self.privacy_epoch.wrapping_add(1);
            self.plugins.cancel_host_annotations();
            self.photo_edits = Default::default();
            self.set_photo_filter(Default::default());
            self.cancel_in_flight_media_loads();
            if self.catalog.invalidate_capture_sort() {
                self.rebuild_directory_rows();
            }
            // A private video's folder stays private until another public open.
            self.playback.forget_folder_skip();
            if !self.is_queue_active_for_current() {
                self.queue_stop_after_current = false;
            }
        }
    }

    pub fn set_privacy_mode(&mut self, enabled: bool) -> WorkbenchDomainChanges {
        let changes = self.workbench.set_privacy_mode(enabled);
        self.sync_privacy();
        changes
    }

    pub fn toggle_privacy_mode(&mut self) -> (bool, WorkbenchDomainChanges) {
        let enabled = !self.workbench.settings.privacy_mode;
        (enabled, self.set_privacy_mode(enabled))
    }

    pub fn set_on_eof(&mut self, val: OnEof) -> WorkbenchDomainChanges {
        if !val.is_loop_file() {
            self.last_non_loop_on_eof = val;
        }
        let changes = self.workbench.set_on_eof(val);
        self.playback.session_mut().set_on_eof_loop(val);
        changes
    }

    pub fn set_hwdec(&mut self, val: Hwdec) -> WorkbenchDomainChanges {
        let changes = self.workbench.set_hwdec(val);
        self.playback.session_mut().set_hwdec(val);
        changes
    }

    pub fn set_sub_lang(&mut self, val: SubLang) -> WorkbenchDomainChanges {
        let changes = self.workbench.set_sub_lang(val);
        self.playback.session_mut().set_sub_lang(val);
        changes
    }

    pub fn step_sub_scale(&mut self, delta: f64) -> WorkbenchDomainChanges {
        let (scale, changes) = self.workbench.step_sub_scale(delta);
        self.playback.session_mut().set_sub_scale(scale);
        changes
    }

    pub fn reset_sub_scale(&mut self) -> WorkbenchDomainChanges {
        let (scale, changes) = self.workbench.reset_sub_scale();
        self.playback.session_mut().set_sub_scale(scale);
        changes
    }

    pub fn set_audio_device(
        &mut self,
        dev_name: String,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let changes = self.workbench.set_audio_device(dev_name.clone());
        let playback_out = self
            .playback
            .execute_command(Command::SetAudioDevice(dev_name));
        (playback_out, changes)
    }

    /// Guardrail #3: exits any active plugin preset, reverts non-appearance preset overrides
    /// back to personal baseline (so they are never baked into `settings.conf`), disables all
    /// active `UiTheme` plugins, dismisses plugin modals, clears active plugin theme selection,
    /// restores Graphite appearance + `"default"` preset, and pushes restored settings to playback.
    pub fn reset_appearance(&mut self, now: Instant) -> ResetAppearanceOutcome {
        let mut plugin_outcome = PluginBatchOutcome::default();
        if let Some(pid) =
            iris_core::preset::parse_plugin_preset_id(&self.workbench.settings.active_preset)
        {
            let pid = pid.to_owned();
            let out =
                self.with_plugin_ctx(|ctrl, ctx| ctrl.send_preset_deactivated(ctx, &pid, now));
            plugin_outcome.merge(out);
        }
        self.plugins.clear_deferred_preset_activation();
        // Revert untouched preset-owned fields BEFORE disabling offending theme plugins so
        // non-appearance overrides (`window_size`, `seek_step`, `sub_scale`, `on_eof`, etc.)
        // are restored to the user's clean baseline while emergency plugin disables still win.
        let reverted_tr = self.workbench.revert_active_preset_for_appearance_reset();
        let plugins = &mut self.plugins;
        let player = self.playback.session_mut();
        let settings = &mut self.workbench.settings;
        let (cleared_sidebar_plugins, reset_out) =
            self.catalog.with_plugin_parts(|store, active_source| {
                plugins.reset_theme_plugins_and_modals(player, store, settings, active_source, now)
            });
        plugin_outcome.merge(reset_out);
        let workbench = self
            .workbench
            .finish_appearance_reset(Some(reverted_tr.clone()));
        let active_settings = self.workbench.settings.clone();
        self.playback.session_mut().apply_settings(&active_settings);
        if let Some(speed) = reverted_tr.speed {
            let _ = self
                .playback
                .session_mut()
                .execute(Command::SetSpeed(speed));
        }
        if let Some(aspect) = reverted_tr.aspect {
            let _ = self
                .playback
                .session_mut()
                .execute(Command::SetAspect(aspect));
        }
        if reverted_tr.restore_local_source && !self.catalog.active_source().is_local() {
            plugin_outcome.merge(self.browse_local_source());
        }
        if let Some(mode) = reverted_tr.sidebar_mode {
            self.set_sidebar_mode(mode);
        }
        self.reconcile_plugin_outcome(&mut plugin_outcome);
        ResetAppearanceOutcome {
            cleared_sidebar_plugins,
            plugin_outcome,
            workbench,
        }
    }

    /// Validates all selected configuration sections before restoring them from a portable backup
    /// bundle, reconciling playback settings, locale, catalog sort order, plugin enablement,
    /// auto-update policy, plugin themes, and active workspace preset state.
    pub fn import_profile_bundle_bytes(
        &mut self,
        bytes: &[u8],
        selection: BackupSelection,
        now: Instant,
    ) -> Result<(BackupImportOutcome, PluginBatchOutcome), BackupError> {
        let prev_auto_update = self.workbench.settings.auto_update;
        let prev_active_preset = self.workbench.settings.active_preset.clone();
        let mut outcome = self.workbench.import_profile_bundle_bytes(
            bytes,
            selection,
            self.catalog.locations_mut(),
        )?;
        let mut plugin_outcome = PluginBatchOutcome::default();
        if outcome.settings_changed {
            self.sync_privacy();
            if let Some(old_pid) = iris_core::preset::parse_plugin_preset_id(&prev_active_preset) {
                let old_pid = old_pid.to_owned();
                let out = self
                    .with_plugin_ctx(|ctrl, ctx| ctrl.send_preset_deactivated(ctx, &old_pid, now));
                plugin_outcome.merge(out);
            }
            self.plugins.clear_deferred_preset_activation();
            if outcome.workbench.locale_changed {
                let tag = self.system_locale_tag.clone();
                let _ = self.set_system_locale_tag(tag);
            }
            let active_settings = self.workbench.settings.clone();
            self.playback.session_mut().apply_settings(&active_settings);
            if (self.catalog.sort_by(), self.catalog.sort_order())
                != (active_settings.sort_by, active_settings.sort_order)
            {
                let cur_uri = self.playback.session().current_media_uri();
                let cur_local = self.playback.session().current();
                self.catalog.set_sort(
                    active_settings.sort_by,
                    active_settings.sort_order,
                    &self.plugins,
                    cur_uri.as_ref(),
                    cur_local,
                );
            }
            // Reconcile live plugin enablement against restored `settings.disabled_plugins`.
            let plugin_toggles: Vec<(String, bool)> = self
                .plugins
                .list()
                .iter()
                .filter_map(|p| {
                    let want_enabled = !active_settings.disabled_plugins.iter().any(|d| d == &p.id);
                    (p.enabled != want_enabled).then(|| (p.id.clone(), want_enabled))
                })
                .collect();
            let toggled_plugins = !plugin_toggles.is_empty();
            for (pid, want_enabled) in plugin_toggles {
                let out = self.with_plugin_ctx(|ctrl, ctx| {
                    ctrl.toggle_plugin_enabled(ctx, &pid, want_enabled, now)
                });
                plugin_outcome.merge(out);
            }
            if toggled_plugins {
                self.reconcile_plugin_outcome(&mut plugin_outcome);
                if plugin_outcome.dirty_slots.theme || plugin_outcome.domain.theme_changed {
                    outcome.workbench.theme_changed = true;
                    outcome.workbench.layout_changed = true;
                }
            }
            // Reconcile updater lifecycle against restored `settings.auto_update`.
            match active_settings.auto_update {
                AutoUpdateMode::Off => {
                    if self.updater.cancel_and_reset() {
                        outcome.workbench.changed = true;
                    }
                }
                AutoUpdateMode::AutoDownload
                    if prev_auto_update != AutoUpdateMode::AutoDownload =>
                {
                    if !self.updater.download_available() {
                        let _ = self.updater.check_for_updates(
                            false,
                            AutoUpdateMode::AutoDownload,
                            now,
                        );
                    }
                }
                AutoUpdateMode::NotifyOnly if prev_auto_update == AutoUpdateMode::Off => {
                    let _ = self
                        .updater
                        .check_for_updates(false, AutoUpdateMode::NotifyOnly, now);
                }
                _ => {}
            }
            if self.reconcile_missing_plugin_theme() {
                outcome.workbench.theme_changed = true;
            } else {
                let theme_id = self.workbench.settings.theme_id.clone();
                if self.plugins.select_theme(&theme_id).is_err() {
                    let _ = self.plugins.select_theme("graphite");
                    let _ = self.workbench.set_theme_id("graphite");
                    outcome.workbench.theme_changed = true;
                }
            }
            // Reconcile imported `active_preset` onto `PresetRuntime` and live settings.
            let wanted = self.workbench.settings.active_preset.trim().to_owned();
            if wanted.is_empty() || wanted == "default" {
                if self.workbench.settings.active_preset != "default" {
                    self.workbench
                        .preset_rt
                        .reset_active_preset_to_default(&mut self.workbench.settings);
                }
            } else if iris_core::preset::is_plugin_preset_id(&wanted) {
                self.workbench.pending_startup_preset = Some(wanted);
                if let Some(sw) = self.reconcile_plugin_presets(None, now) {
                    plugin_outcome.merge(sw.plugin_outcome);
                    outcome.workbench.merge(sw.workbench);
                }
            } else if let Some(preset) = self.workbench.presets().get(&wanted).cloned() {
                let initial_layout = self.capture_current_layout_snap(None);
                let step = self
                    .workbench
                    .apply_resolved_startup_preset(&preset, initial_layout);
                let sw = self.finish_preset_switch_step(&wanted, preset.name, step, false, now);
                plugin_outcome.merge(sw.plugin_outcome);
                outcome.workbench.merge(sw.workbench);
            } else if !self.workbench.is_presets_write_blocked() {
                if wanted == "minimal" {
                    self.workbench
                        .preset_rt
                        .reset_active_preset_to_default(&mut self.workbench.settings);
                    let frame_change = self.workbench.set_window_frame(WindowFrame::Frameless);
                    outcome.workbench.merge(frame_change);
                } else {
                    self.workbench
                        .preset_rt
                        .reset_active_preset_to_default(&mut self.workbench.settings);
                }
            }
        } else if outcome.presets_changed {
            let cur_active = self.workbench.settings.active_preset.clone();
            if cur_active != "default"
                && !iris_core::preset::is_plugin_preset_id(&cur_active)
                && !iris_core::preset::PresetManager::is_builtin_id(&cur_active)
            {
                let target_id = if self.workbench.presets().get(&cur_active).is_some() {
                    cur_active.as_str()
                } else {
                    "default"
                };
                if let Some(sw) = self.switch_preset(target_id, None, now) {
                    plugin_outcome.merge(sw.plugin_outcome);
                    outcome.workbench.merge(sw.workbench);
                }
            }
        }
        Ok((outcome, plugin_outcome))
    }

    pub(super) fn reconcile_missing_plugin_theme(&mut self) -> bool {
        let plugins = &self.plugins;
        let fell_back = self.workbench.ensure_valid_plugin_theme(|pid| {
            plugins
                .list()
                .iter()
                .any(|p| p.id == pid && p.has_ui_theme_grant())
        });
        if fell_back {
            let _ = self.plugins.select_theme("graphite");
        }
        fell_back
    }
}
