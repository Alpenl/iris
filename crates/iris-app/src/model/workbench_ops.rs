//! Cross-controller workbench coordination on [`super::AppModel`]: sparse preset
//! switching, `ResetAppearance`, effective chrome overrides, and settings synced to
//! playback/updater. Single-controller workbench mutations live on
//! [`crate::workbench::WorkbenchController`] via [`AppModel::workbench_mut`].

use std::time::Instant;

use iris_api::{BarPlacement, OsdAnchor, ShellLayoutSpec, SidebarTabId, UiThemeSpec};
use iris_core::backup::{BackupError, BackupSelection};
use iris_core::player::Command;
use iris_core::preset::{PresetCaptureScope, PresetLayout, SidebarMode};
use iris_core::settings::{AutoUpdateMode, Hwdec, OnEof, SubLang};

use super::AppModel;
use crate::playback::{PlaybackActionOutcome, SessionPort};
use crate::plugins::PluginBatchOutcome;
use crate::workbench::{
    BackupImportOutcome, WorkbenchDomainChanges, builtin_shell_layout, core_to_api_osd_anchor,
    merge_shell_layout, validate_shell_layout,
};

/// Combined multi-domain outcome of switching workspace presets (`activate_preset`).
#[derive(Debug)]
pub struct PresetSwitchOutcome {
    pub preset_id: String,
    pub cleared_sidebar_plugins: Vec<String>,
    pub plugin_outcome: PluginBatchOutcome,
    pub command_errors: Vec<anyhow::Error>,
    pub workbench: WorkbenchDomainChanges,
}

/// Combined outcome of saving current state as a custom preset and activating it.
#[derive(Debug)]
pub struct PresetSaveOutcome {
    pub saved_id: String,
    pub saved_name: String,
    pub switched: PresetSwitchOutcome,
}

/// Combined outcome of deleting a custom preset (including fallback to `"default"` when active).
#[derive(Debug)]
pub struct PresetDeleteOutcome {
    pub deleted_id: String,
    pub fallback_switch: Option<PresetSwitchOutcome>,
    pub workbench: WorkbenchDomainChanges,
}

/// Combined outcome of the `ResetAppearance` emergency shortcut (`⌘⌥⇧R` / `Ctrl+Alt+Shift+R`).
#[derive(Debug)]
pub struct ResetAppearanceOutcome {
    pub cleared_sidebar_plugins: Vec<String>,
    pub plugin_outcome: PluginBatchOutcome,
    pub workbench: WorkbenchDomainChanges,
}

impl<S> AppModel<S> {
    /// Selects the active plugin theme (when `theme_id` has `"plugin:"` prefix) and returns
    /// `(theme_id, plugin_theme_spec, ui_font_scale)` for resolving GPUI `ThemeTokens`.
    pub fn select_active_theme(&mut self) -> (String, Option<UiThemeSpec>, f32) {
        let theme_id = self.workbench.settings.theme_id.clone();
        let (plugin_theme, _) = self.plugins.select_theme(&theme_id);
        (
            theme_id,
            plugin_theme,
            self.workbench.settings.ui_font_scale,
        )
    }

    pub fn effective_hide_titlebar(&self) -> bool {
        let (_, chrome) = self.plugins.active_ui_overrides();
        if let Some(hide) = chrome.and_then(|c| c.hide_titlebar) {
            return hide;
        }
        if let Some(custom_vis) = self
            .workbench
            .layout
            .custom()
            .and_then(|c| c.titlebar.as_ref())
            .map(|b| !b.visible)
        {
            return custom_vis;
        }
        self.workbench.settings.hide_titlebar
    }

    pub fn effective_floating_dock(&self) -> bool {
        let (_, chrome) = self.plugins.active_ui_overrides();
        chrome
            .and_then(|c| c.floating_dock)
            .unwrap_or(self.workbench.settings.floating_dock)
    }

    pub fn effective_show_titlebar_meta(&self) -> bool {
        let (_, chrome) = self.plugins.active_ui_overrides();
        chrome
            .and_then(|c| c.show_titlebar_meta)
            .unwrap_or(self.workbench.settings.show_titlebar_meta)
    }

    pub fn effective_compact_controls(&self) -> bool {
        let (_, chrome) = self.plugins.active_ui_overrides();
        chrome
            .and_then(|c| c.compact_controls)
            .unwrap_or(self.workbench.settings.compact_controls)
    }

    /// Resolves the merged declarative shell layout in priority order:
    /// `template ← plugin chrome.layout ← active preset shell_layout ← user layout.json`.
    pub fn effective_shell_layout(&self) -> ShellLayoutSpec {
        let mut spec = builtin_shell_layout(&self.workbench.settings.layout_template);
        let (_, chrome) = self.plugins.active_ui_overrides();
        if let Some(plugin_layout) = chrome.as_ref().and_then(|c| c.layout.as_ref()) {
            merge_shell_layout(&mut spec, plugin_layout);
        }
        if let Some(preset) = self
            .workbench
            .presets
            .get(&self.workbench.settings.active_preset)
            && let Some(raw_layout) = preset.layout.as_ref().and_then(|l| l.shell_layout.as_ref())
            && let Ok(parsed) = serde_json::from_value::<ShellLayoutSpec>(raw_layout.clone())
            && validate_shell_layout(&parsed).is_ok()
        {
            merge_shell_layout(&mut spec, &parsed);
        }
        let has_custom_dock_video = self
            .workbench
            .layout
            .custom()
            .is_some_and(|c| c.dock_video.is_some());
        let has_custom_dock_audio = self
            .workbench
            .layout
            .custom()
            .is_some_and(|c| c.dock_audio.is_some());
        let has_custom_dock_photo = self
            .workbench
            .layout
            .custom()
            .is_some_and(|c| c.dock_photo.is_some());
        if let Some(user_layout) = self.workbench.layout.custom() {
            merge_shell_layout(&mut spec, user_layout);
        }
        // Keep `floating_dock` setting synchronized when the bar placement wasn't explicitly overridden in `layout.json`.
        let floating = self.effective_floating_dock();
        for (bar_opt, has_custom) in [
            (&mut spec.dock_video, has_custom_dock_video),
            (&mut spec.dock_audio, has_custom_dock_audio),
            (&mut spec.dock_photo, has_custom_dock_photo),
        ] {
            if !has_custom && let Some(bar) = bar_opt.as_mut() {
                bar.placement = match (bar.placement, floating) {
                    (BarPlacement::TopDocked | BarPlacement::TopFloating, true) => {
                        BarPlacement::TopFloating
                    }
                    (BarPlacement::TopDocked | BarPlacement::TopFloating, false) => {
                        BarPlacement::TopDocked
                    }
                    (_, true) => BarPlacement::BottomFloating,
                    (_, false) => BarPlacement::BottomDocked,
                };
            }
        }
        if let Some(tb) = spec.titlebar.as_mut()
            && self.effective_hide_titlebar()
        {
            tb.visible = false;
        }
        spec.osd_anchor = Some(self.effective_osd_anchor());
        spec
    }

    pub fn effective_osd_anchor(&self) -> OsdAnchor {
        if let Some(anchor) = self.workbench.layout.custom().and_then(|c| c.osd_anchor) {
            return anchor;
        }
        let (_, chrome) = self.plugins.active_ui_overrides();
        if let Some(anchor) = chrome
            .as_ref()
            .and_then(|c| c.layout.as_ref())
            .and_then(|l| l.osd_anchor)
        {
            return anchor;
        }
        core_to_api_osd_anchor(self.workbench.settings.osd_anchor)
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

    pub fn effective_sidebar_tabs(&self) -> Vec<SidebarTabId> {
        self.effective_shell_layout()
            .sidebar_tabs
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| SidebarTabId::ALL.to_vec())
    }

    pub fn set_sidebar_mode(&mut self, mode: SidebarMode) {
        self.catalog.set_sidebar_mode(mode);
    }

    pub fn cycle_sidebar_mode(&mut self) -> SidebarMode {
        self.catalog.cycle_sidebar_mode()
    }

    pub fn set_auto_update_mode(
        &mut self,
        mode: AutoUpdateMode,
        now: Instant,
    ) -> Option<WorkbenchDomainChanges> {
        let changes = self.workbench.set_auto_update_mode(mode)?;
        match mode {
            AutoUpdateMode::AutoDownload => {
                if !self.updater.download_available() {
                    let _ = self.updater.check_for_updates(false, mode, now);
                }
            }
            AutoUpdateMode::NotifyOnly => {
                let _ = self.updater.check_for_updates(false, mode, now);
            }
            AutoUpdateMode::Off => {
                self.updater.shutdown();
            }
        }
        Some(changes)
    }
}

impl<S: SessionPort> AppModel<S> {
    pub fn set_on_eof(&mut self, val: OnEof) -> WorkbenchDomainChanges {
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

    /// Switches to `id` (`"default"` or any built-in/custom preset), coordinating `PresetRuntime`,
    /// exit/entry plugin hooks, plugin enable/disable deltas, sidebar mode & sort sync,
    /// and playback session settings.
    pub fn activate_preset(
        &mut self,
        id: &str,
        window_size: Option<(f32, f32)>,
        now: Instant,
    ) -> Option<PresetSwitchOutcome> {
        let current_layout = PresetLayout {
            sidebar_mode: self.catalog.sidebar_mode(),
            window_size,
        };
        let step = self.workbench.switch_preset(id, current_layout)?;
        let preset_id = step.transition.preset_id.clone();
        let mut plugin_outcome = PluginBatchOutcome::default();
        let mut cleared_sidebar_plugins = Vec::new();
        let mut command_errors = Vec::new();

        if !step.transition.on_exit_commands.is_empty() {
            let exit_cmds = step.transition.on_exit_commands;
            let out =
                self.with_plugin_ctx(|ctrl, ctx| ctrl.send_exit_commands(ctx, exit_cmds, now));
            plugin_outcome.merge(out);
        }

        if step.prev_disabled_plugins != self.workbench.settings.disabled_plugins {
            let all_ids: Vec<String> = self.plugins.list().iter().map(|p| p.id.clone()).collect();
            for pid in all_ids {
                let enable = !self
                    .workbench
                    .settings
                    .disabled_plugins
                    .iter()
                    .any(|d| d == &pid);
                if enable != step.prev_disabled_plugins.iter().any(|d| d == &pid) {
                    continue;
                }
                if !enable {
                    cleared_sidebar_plugins.push(pid.clone());
                }
                let out = self.with_plugin_ctx(|ctrl, ctx| {
                    ctrl.toggle_plugin_enabled(ctx, &pid, enable, now)
                });
                plugin_outcome.merge(out);
            }
        }

        if !step.transition.plugin_commands.is_empty() {
            let entry_cmds = step.transition.plugin_commands;
            let out = self
                .with_plugin_ctx(|ctrl, ctx| ctrl.queue_deferred_commands(ctx, entry_cmds, now));
            plugin_outcome.merge(out);
        }

        if let Some(mode) = step.transition.sidebar_mode {
            self.catalog.set_sidebar_mode(mode);
        }
        if (self.catalog.sort_by(), self.catalog.sort_order())
            != (
                self.workbench.settings.sort_by,
                self.workbench.settings.sort_order,
            )
        {
            let cur_uri = self.playback.session().current_media_uri();
            let cur_local = self.playback.session().current();
            self.catalog.set_sort(
                self.workbench.settings.sort_by,
                self.workbench.settings.sort_order,
                &self.plugins,
                cur_uri.as_ref(),
                cur_local,
            );
        }

        if let Some(sp) = step.transition.speed
            && let Some(err) = self.playback.execute_command(Command::SetSpeed(sp)).error
        {
            command_errors.push(err);
        }
        if let Some(asp) = step.transition.aspect
            && let Some(err) = self.playback.execute_command(Command::SetAspect(asp)).error
        {
            command_errors.push(err);
        }

        let active_settings = self.workbench.settings.clone();
        self.playback.session_mut().apply_settings(&active_settings);
        self.reconcile_plugin_outcome(&mut plugin_outcome);
        let mut workbench = step.changes;
        if plugin_outcome.dirty_slots.theme || plugin_outcome.domain.theme_changed {
            workbench.theme_changed = true;
        }
        if self.reconcile_missing_plugin_theme() {
            workbench.theme_changed = true;
        }

        Some(PresetSwitchOutcome {
            preset_id,
            cleared_sidebar_plugins,
            plugin_outcome,
            command_errors,
            workbench,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_current_as_preset(
        &mut self,
        name: String,
        description: String,
        scope: PresetCaptureScope,
        default_name: &str,
        window_size: Option<(f32, f32)>,
        now: Instant,
    ) -> PresetSaveOutcome {
        let (speed, aspect) = {
            let st = self.playback.session().state();
            (st.speed, st.aspect)
        };
        let saved = self.workbench.capture_and_save_custom_preset(
            name,
            description,
            scope,
            default_name,
            self.catalog.sidebar_mode(),
            window_size,
            speed,
            aspect,
        );
        let switched = self
            .activate_preset(&saved.saved_id, window_size, now)
            .expect("newly saved custom preset exists");
        PresetSaveOutcome {
            saved_id: saved.saved_id,
            saved_name: saved.saved_name,
            switched,
        }
    }

    pub fn update_preset_from_current(
        &mut self,
        id: &str,
        scope: PresetCaptureScope,
        window_size: Option<(f32, f32)>,
    ) -> Option<WorkbenchDomainChanges> {
        let (speed, aspect) = {
            let st = self.playback.session().state();
            (st.speed, st.aspect)
        };
        self.workbench.update_custom_preset(
            id,
            scope,
            self.catalog.sidebar_mode(),
            window_size,
            speed,
            aspect,
        )
    }

    pub fn delete_custom_preset(
        &mut self,
        id: &str,
        window_size: Option<(f32, f32)>,
        now: Instant,
    ) -> Option<PresetDeleteOutcome> {
        let step = self.workbench.delete_custom_preset(id)?;
        let mut workbench = step.changes;
        let fallback_switch = if step.was_active {
            let switched = self.activate_preset("default", window_size, now);
            if let Some(ref sw) = switched {
                workbench.merge(sw.workbench.clone());
            }
            switched
        } else {
            None
        };
        Some(PresetDeleteOutcome {
            deleted_id: step.deleted_id,
            fallback_switch,
            workbench,
        })
    }

    /// Guardrail #3: disables all active `UiTheme` plugins, dismisses plugin modals, clears
    /// chrome/button overrides, and restores the default Graphite theme.
    pub fn reset_appearance(&mut self, now: Instant) -> ResetAppearanceOutcome {
        let plugins = &mut self.plugins;
        let player = self.playback.session_mut();
        let settings = &mut self.workbench.settings;
        let (cleared_sidebar_plugins, mut plugin_outcome) =
            self.catalog.with_plugin_parts(|store, active_source| {
                plugins.reset_theme_plugins_and_modals(player, store, settings, active_source, now)
            });
        self.reconcile_plugin_outcome(&mut plugin_outcome);
        let workbench = self.workbench.finish_appearance_reset();
        ResetAppearanceOutcome {
            cleared_sidebar_plugins,
            plugin_outcome,
            workbench,
        }
    }

    /// Atomically validates and restores selected configuration sections from a portable backup
    /// bundle, reconciling playback settings, locale, catalog sort order, and plugin themes.
    pub fn import_profile_bundle_bytes(
        &mut self,
        bytes: &[u8],
        selection: BackupSelection,
        now: Instant,
    ) -> Result<(BackupImportOutcome, PluginBatchOutcome), BackupError> {
        let mut outcome = self.workbench.import_profile_bundle_bytes(
            bytes,
            selection,
            self.catalog.locations_mut(),
        )?;
        let mut plugin_outcome = PluginBatchOutcome::default();
        if outcome.settings_changed {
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
            if !outcome.deferred_plugin_commands.is_empty() {
                let cmds = outcome.deferred_plugin_commands.clone();
                let out =
                    self.with_plugin_ctx(|ctrl, ctx| ctrl.queue_deferred_commands(ctx, cmds, now));
                plugin_outcome.merge(out);
                self.reconcile_plugin_outcome(&mut plugin_outcome);
            }
            if self.reconcile_missing_plugin_theme() {
                outcome.workbench.theme_changed = true;
            }
        }
        Ok((outcome, plugin_outcome))
    }

    pub(super) fn reconcile_missing_plugin_theme(&mut self) -> bool {
        let plugins = &self.plugins;
        self.workbench
            .ensure_valid_plugin_theme(|pid| plugins.list().iter().any(|p| p.id == pid))
    }
}
