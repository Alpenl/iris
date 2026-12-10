//! Cross-controller workbench coordination on [`super::AppModel`]: single-source-of-truth
//! `Theme × ChromeStyle`, explicit `UiTheme` permission enforcement, sidebar visibility
//! contract, `ResetAppearance`, backup import/export, and settings synced to playback/updater.
//! Single-controller workbench mutations live on [`crate::workbench::WorkbenchController`]
//! via [`AppModel::workbench_mut`].

use std::fmt;
use std::time::Instant;

use iris_api::v2::ErrorCode;
use iris_api::{DockMode, SidebarEntryPlacement, TitlebarMode, UiThemeSpec};
use iris_core::backup::{BackupError, BackupSelection};
use iris_core::catalog::SidebarMode;
use iris_core::player::Command;
use iris_core::settings::{
    AutoUpdateMode, ChromeStylePreference, FitWindowToVideoPreference, Hwdec, OnEof, OsdAnchor,
    ResolvedChromeStyle, SubLang,
};

use super::AppModel;
use crate::playback::{PlaybackActionOutcome, SessionPort};
use crate::plugins::{
    PluginBatchOutcome, PluginThemeOption, PluginThemeStatus, api_to_resolved_chrome_style,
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

/// Single authoritative resolved window-shell layout configuration:
/// `explicit user ChromeStylePreference > Auto + active theme.shell > active theme.preferred_chrome_style > Standard`.
///
/// Session-only hints (`sidebar_width`) never mutate `settings.conf`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EffectiveShellConfig {
    pub chrome_style: ResolvedChromeStyle,
    pub titlebar: TitlebarMode,
    pub dock: DockMode,
    pub hide_dividers: bool,
    pub sidebar_entries: SidebarEntryPlacement,
    pub viewport_drag_window: bool,
    pub fit_window_to_video: bool,
    /// Optional session-only sidebar width hint clamped to `160.0..=640.0`.
    pub sidebar_width: Option<f32>,
    /// Floating dock max width: `Some(0.0)` = full-width, `Some(420.0..=1600.0)` = custom cap, `None` = default.
    pub floating_dock_max_width: Option<f32>,
    /// Outer margin around floating/hover dock clamped to `0.0..=48.0`.
    pub dock_margin: Option<f32>,
}

impl EffectiveShellConfig {
    /// Returns the baseline shell layout for a concrete [`ResolvedChromeStyle`] preset.
    pub const fn preset(chrome_style: ResolvedChromeStyle) -> Self {
        match chrome_style {
            ResolvedChromeStyle::Standard | ResolvedChromeStyle::DualRow => Self {
                chrome_style,
                titlebar: TitlebarMode::Docked,
                dock: DockMode::BottomHover,
                hide_dividers: false,
                sidebar_entries: SidebarEntryPlacement::Auto,
                viewport_drag_window: false,
                fit_window_to_video: false,
                sidebar_width: None,
                floating_dock_max_width: None,
                dock_margin: None,
            },
            ResolvedChromeStyle::Floating => Self {
                chrome_style,
                titlebar: TitlebarMode::OverlayHover,
                dock: DockMode::FloatingAutoHide,
                hide_dividers: false,
                sidebar_entries: SidebarEntryPlacement::Auto,
                viewport_drag_window: true,
                fit_window_to_video: false,
                sidebar_width: None,
                floating_dock_max_width: None,
                dock_margin: None,
            },
            ResolvedChromeStyle::Minimal => Self {
                chrome_style,
                titlebar: TitlebarMode::Hidden,
                dock: DockMode::BottomHover,
                hide_dividers: true,
                sidebar_entries: SidebarEntryPlacement::Auto,
                viewport_drag_window: true,
                fit_window_to_video: false,
                sidebar_width: None,
                floating_dock_max_width: None,
                dock_margin: None,
            },
        }
    }

    /// Resolves effective shell configuration with strict user-override precedence:
    /// `explicit user ChromeStylePreference > Auto + theme.shell > theme.preferred_chrome_style > Standard`.
    pub fn resolve(pref: ChromeStylePreference, theme: Option<&UiThemeSpec>) -> Self {
        Self::resolve_from_hints(
            pref,
            theme.and_then(|t| t.preferred_chrome_style),
            theme.and_then(|t| t.shell.as_ref()),
        )
    }

    pub(crate) fn resolve_from_hints(
        pref: ChromeStylePreference,
        preferred_chrome_style: Option<iris_api::ChromeStyle>,
        shell: Option<&iris_api::UiShellSpec>,
    ) -> Self {
        match pref {
            ChromeStylePreference::Standard => Self::preset(ResolvedChromeStyle::Standard),
            ChromeStylePreference::Floating => Self::preset(ResolvedChromeStyle::Floating),
            ChromeStylePreference::DualRow => Self::preset(ResolvedChromeStyle::DualRow),
            ChromeStylePreference::Minimal => Self::preset(ResolvedChromeStyle::Minimal),
            ChromeStylePreference::Auto => {
                let base_style = preferred_chrome_style
                    .map(api_to_resolved_chrome_style)
                    .unwrap_or(ResolvedChromeStyle::Standard);
                let mut cfg = Self::preset(base_style);
                if let Some(shell) = shell {
                    if let Some(titlebar) = shell.titlebar {
                        cfg.titlebar = titlebar;
                    }
                    if let Some(dock) = shell.dock {
                        cfg.dock = match dock {
                            // Bottom playback/status bar uses hover-to-reveal overlay semantics
                            // with zero docked height across chrome styles; explicit Hidden stays hidden.
                            DockMode::Docked => DockMode::BottomHover,
                            other => other,
                        };
                    }
                    if let Some(hide_dividers) = shell.hide_dividers {
                        cfg.hide_dividers = hide_dividers;
                    }
                    if let Some(sidebar_entries) = shell.sidebar_entries {
                        cfg.sidebar_entries = sidebar_entries;
                    }
                    if let Some(viewport_drag_window) = shell.viewport_drag_window {
                        cfg.viewport_drag_window = viewport_drag_window;
                    }
                    if let Some(fit_window_to_video) = shell.fit_window_to_video {
                        cfg.fit_window_to_video = fit_window_to_video;
                    }
                    cfg.sidebar_width = shell
                        .sidebar_width
                        .filter(|v| v.is_finite())
                        .map(|v| v.clamp(160.0, 640.0));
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
        }
    }

    pub const fn with_fit_window_to_video(mut self, pref: FitWindowToVideoPreference) -> Self {
        match pref {
            FitWindowToVideoPreference::Auto => {}
            FitWindowToVideoPreference::On => self.fit_window_to_video = true,
            FitWindowToVideoPreference::Off => self.fit_window_to_video = false,
        }
        self
    }

    pub const fn shows_sidebar_entries(&self) -> bool {
        matches!(
            self.sidebar_entries,
            SidebarEntryPlacement::Top | SidebarEntryPlacement::Bottom
        ) || (matches!(self.sidebar_entries, SidebarEntryPlacement::Auto)
            && matches!(self.titlebar, TitlebarMode::Hidden))
    }

    pub const fn sidebar_entries_at_top(&self) -> bool {
        matches!(self.sidebar_entries, SidebarEntryPlacement::Top)
    }

    pub const fn sidebar_entries_at_bottom(&self) -> bool {
        matches!(self.sidebar_entries, SidebarEntryPlacement::Bottom)
            || (matches!(self.sidebar_entries, SidebarEntryPlacement::Auto)
                && matches!(self.titlebar, TitlebarMode::Hidden))
    }

    /// Returns `true` when the playback dock should keep its 2-row (`DualRow`) layout while visible.
    pub const fn dock_is_dual_row(&self) -> bool {
        matches!(self.chrome_style, ResolvedChromeStyle::DualRow)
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

    /// Returns the `ChromeStyle` preferred by the currently active plugin theme, if any.
    pub fn theme_preferred_chrome_style(&self) -> Option<ResolvedChromeStyle> {
        self.plugins
            .active_theme_summary()
            .and_then(|t| t.preferred_chrome_style)
            .map(api_to_resolved_chrome_style)
    }

    /// Single authoritative resolution of the active host chrome style:
    /// `User explicit ChromeStylePreference > Active plugin theme preferred_chrome_style > Standard`.
    pub fn effective_chrome_style(&self) -> ResolvedChromeStyle {
        match self.workbench.settings.chrome_style {
            ChromeStylePreference::Standard => ResolvedChromeStyle::Standard,
            ChromeStylePreference::Floating => ResolvedChromeStyle::Floating,
            ChromeStylePreference::DualRow => ResolvedChromeStyle::DualRow,
            ChromeStylePreference::Minimal => ResolvedChromeStyle::Minimal,
            ChromeStylePreference::Auto => self
                .theme_preferred_chrome_style()
                .unwrap_or(ResolvedChromeStyle::Standard),
        }
    }

    /// Single authoritative resolution of the active window shell layout configuration
    /// combining user `chrome_style` preference, active plugin `theme.preferred_chrome_style`,
    /// and declarative `theme.shell` overrides.
    pub fn effective_shell_config(&self) -> EffectiveShellConfig {
        let summary = self.plugins.active_theme_summary();
        EffectiveShellConfig::resolve_from_hints(
            self.workbench.settings.chrome_style,
            summary.and_then(|t| t.preferred_chrome_style),
            summary.and_then(|t| t.shell.as_ref()),
        )
        .with_fit_window_to_video(self.workbench.settings.fit_window_to_video)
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

    /// Updates persisted `settings.chrome_style` cleanly with no destructive side effects.
    pub fn set_chrome_style(&mut self, pref: ChromeStylePreference) -> WorkbenchDomainChanges {
        self.workbench.set_chrome_style(pref)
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
    /// `(theme_id, plugin_theme_spec, ui_font_scale)` for resolving UI `ThemeTokens`.
    ///
    /// If a persisted `"plugin:<id>"` theme is rejected by permissions or validation, falls back
    /// cleanly to `"graphite"` instead of silently swallowing the error.
    pub fn select_active_theme(&mut self) -> (String, Option<UiThemeSpec>, f32) {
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
            self.workbench.settings.ui_font_scale,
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
        let (plugin_id, preset_id) =
            iris_core::preset::parse_plugin_preset_id(&self.workbench.settings.active_preset)?;
        self.plugins
            .preset_claims_sidebar(plugin_id, preset_id)
            .then_some(plugin_id)
    }

    /// Whether `plugin_id`'s panel, toolbar buttons and status badges are shown right now.
    pub fn plugin_surface_visible(&self, plugin_id: &str) -> bool {
        self.exclusive_sidebar_plugin()
            .is_none_or(|owner| owner == plugin_id)
    }

    /// The sidebar tab on screen. An exclusive plugin preset pins `Plugins` without touching
    /// the stored tab, so leaving the preset shows the user's own tab again.
    pub fn sidebar_mode(&self) -> SidebarMode {
        if self.exclusive_sidebar_plugin().is_some() {
            SidebarMode::Plugins
        } else {
            self.catalog.sidebar_mode()
        }
    }

    /// Zero-allocation slice of visible sidebar tabs: `[Files, Sources, Queue]` plus `Plugins`
    /// ONLY when at least one plugin sidebar panel is active, or just `Plugins` while an
    /// exclusive plugin preset owns the sidebar.
    pub fn effective_sidebar_tabs_slice(&self) -> &'static [SidebarMode] {
        if self.exclusive_sidebar_plugin().is_some() {
            return &[SidebarMode::Plugins];
        }
        const BASE_TABS: &[SidebarMode] =
            &[SidebarMode::Files, SidebarMode::Sources, SidebarMode::Queue];
        const WITH_PLUGINS: &[SidebarMode] = &[
            SidebarMode::Files,
            SidebarMode::Sources,
            SidebarMode::Queue,
            SidebarMode::Plugins,
        ];
        if self.plugins.has_sidebar_panels() {
            WITH_PLUGINS
        } else {
            BASE_TABS
        }
    }

    /// Returns visible sidebar tabs: `[Files, Sources, Queue]` plus `Plugins` ONLY when
    /// at least one plugin sidebar panel is active.
    pub fn effective_sidebar_tabs(&self) -> Vec<SidebarMode> {
        self.effective_sidebar_tabs_slice().to_vec()
    }

    /// Automatically falls back from `SidebarMode::Plugins` to `SidebarMode::Files` when no
    /// plugin sidebar panels remain active.
    pub fn reconcile_sidebar_mode(&mut self) -> bool {
        if self.catalog.sidebar_mode() == SidebarMode::Plugins && !self.plugins.has_sidebar_panels()
        {
            self.catalog.set_sidebar_mode(SidebarMode::Files);
            return true;
        }
        false
    }

    pub fn set_sidebar_mode(&mut self, mode: SidebarMode) {
        let target = if mode == SidebarMode::Plugins && !self.plugins.has_sidebar_panels() {
            SidebarMode::Files
        } else {
            mode
        };
        self.catalog.set_sidebar_mode(target);
    }

    pub fn cycle_sidebar_mode(&mut self) -> SidebarMode {
        if self.exclusive_sidebar_plugin().is_some() {
            return SidebarMode::Plugins;
        }
        let tabs = self.effective_sidebar_tabs_slice();
        let cur = self.catalog.sidebar_mode();
        let next = tabs
            .iter()
            .position(|&m| m == cur)
            .map_or(SidebarMode::Files, |ix| tabs[(ix + 1) % tabs.len()]);
        self.catalog.set_sidebar_mode(next);
        next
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
        if let Some((pid, local_id)) =
            iris_core::preset::parse_plugin_preset_id(&self.workbench.settings.active_preset)
        {
            let pid = pid.to_owned();
            let local_id = local_id.to_owned();
            let out = self.with_plugin_ctx(|ctrl, ctx| {
                ctrl.send_preset_deactivated(ctx, &pid, &local_id, now)
            });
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

    /// Atomically validates and restores selected configuration sections from a portable backup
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
            if let Some((old_pid, old_local_id)) =
                iris_core::preset::parse_plugin_preset_id(&prev_active_preset)
            {
                let old_pid = old_pid.to_owned();
                let old_local_id = old_local_id.to_owned();
                let out = self.with_plugin_ctx(|ctrl, ctx| {
                    ctrl.send_preset_deactivated(ctx, &old_pid, &old_local_id, now)
                });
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
            } else {
                self.workbench
                    .preset_rt
                    .reset_active_preset_to_default(&mut self.workbench.settings);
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
        let _ = self.reconcile_sidebar_mode();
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
