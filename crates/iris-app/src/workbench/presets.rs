//! Sparse workspace preset switching, custom preset capture/update/rename/duplicate/deletion,
//! and `ResetAppearance` baseline reset on [`super::WorkbenchController`].

use iris_core::preset::{
    PresetCaptureScope, PresetLayout, PresetManager, PresetTransition, WorkspacePreset,
};

use super::settings_ops::apply_appearance_reset_defaults;
use super::{WorkbenchController, WorkbenchDomainChanges};

/// Pure workbench state delta produced when switching presets before plugin/player coordination.
#[derive(Clone, Debug)]
pub struct PresetSwitchStep {
    pub prev_preset_id: String,
    pub transition: PresetTransition,
    pub prev_disabled_plugins: Vec<String>,
    pub changes: WorkbenchDomainChanges,
}

/// Pure workbench state delta produced when saving current state as a new custom preset.
#[derive(Clone, Debug)]
pub struct PresetSaveStep {
    pub saved_id: String,
    pub saved_name: String,
}

/// Pure workbench state delta produced when deleting a custom preset.
#[derive(Clone, Debug)]
pub struct PresetDeleteStep {
    pub deleted_id: String,
    pub was_active: bool,
    pub changes: WorkbenchDomainChanges,
}

impl WorkbenchController {
    pub(crate) fn switch_to_resolved_preset(
        &mut self,
        target_id: &str,
        target: Option<&WorkspacePreset>,
        current_layout: PresetLayout,
    ) -> PresetSwitchStep {
        let prev_preset_id = self.settings.active_preset.clone();
        let prev_theme = self.settings.theme_id.clone();
        let prev_scale = self.settings.ui_font_scale;
        let prev_disabled_plugins = self.settings.disabled_plugins.clone();
        let prev_pinned = self.settings.always_on_top;
        self.pending_startup_preset = None;

        let transition =
            self.preset_rt
                .switch_to_preset(target_id, target, &mut self.settings, current_layout);
        let theme_changed = self.settings.theme_id != prev_theme
            || (self.settings.ui_font_scale - prev_scale).abs() > 0.005
            || prev_disabled_plugins != self.settings.disabled_plugins;
        let changes = WorkbenchDomainChanges {
            changed: true,
            theme_changed,
            layout_changed: true,
            keymap_changed: false,
            locale_changed: false,
            always_on_top_changed: (self.settings.always_on_top != prev_pinned
                || self.settings.always_on_top)
                .then_some(self.settings.always_on_top),
            window_resize: transition.window_size,
        };
        PresetSwitchStep {
            prev_preset_id,
            transition,
            prev_disabled_plugins,
            changes,
        }
    }

    pub(crate) fn apply_resolved_startup_preset(
        &mut self,
        preset: &WorkspacePreset,
        initial_layout: PresetLayout,
    ) -> PresetSwitchStep {
        let prev_preset_id = self.settings.active_preset.clone();
        let prev_theme = self.settings.theme_id.clone();
        let prev_scale = self.settings.ui_font_scale;
        let prev_disabled_plugins = self.settings.disabled_plugins.clone();
        let prev_pinned = self.settings.always_on_top;
        self.pending_startup_preset = None;

        let transition =
            self.preset_rt
                .apply_startup_preset(preset, &mut self.settings, initial_layout);
        let theme_changed = self.settings.theme_id != prev_theme
            || (self.settings.ui_font_scale - prev_scale).abs() > 0.005
            || prev_disabled_plugins != self.settings.disabled_plugins;
        let changes = WorkbenchDomainChanges {
            changed: true,
            theme_changed,
            layout_changed: true,
            keymap_changed: false,
            locale_changed: false,
            always_on_top_changed: (self.settings.always_on_top != prev_pinned
                || self.settings.always_on_top)
                .then_some(self.settings.always_on_top),
            window_resize: transition.window_size,
        };
        PresetSwitchStep {
            prev_preset_id,
            transition,
            prev_disabled_plugins,
            changes,
        }
    }

    pub(crate) fn capture_and_save_custom_preset(
        &mut self,
        name: String,
        description: String,
        scope: PresetCaptureScope,
        default_name: &str,
        layout_snap: &PresetLayout,
    ) -> Result<PresetSaveStep, String> {
        let clean_name = name.trim();
        let final_name = if clean_name.is_empty() {
            default_name.to_owned()
        } else {
            clean_name.to_owned()
        };
        let preset = PresetManager::capture_from_current(
            "",
            &final_name,
            description,
            scope,
            &self.settings,
            &self.preset_rt,
            layout_snap,
            None,
        );
        let saved_id = self.presets.save_custom(preset)?;
        let saved_name = self
            .presets
            .get(&saved_id)
            .map(|p| p.name.clone())
            .unwrap_or(final_name);
        Ok(PresetSaveStep {
            saved_id,
            saved_name,
        })
    }

    pub(crate) fn update_custom_preset(
        &mut self,
        id: &str,
        scope: PresetCaptureScope,
        layout_snap: &PresetLayout,
    ) -> Result<Option<WorkbenchDomainChanges>, String> {
        if !self.presets.update_from_current(
            id,
            scope,
            &self.settings,
            &self.preset_rt,
            layout_snap,
        )? {
            return Ok(None);
        }
        if self.settings.active_preset == id
            && let Some(updated) = self.presets.get(id).cloned()
        {
            self.preset_rt
                .sync_updated_active_preset(&updated, &self.settings);
        }
        Ok(Some(WorkbenchDomainChanges::changed()))
    }

    pub(crate) fn rename_custom_preset(
        &mut self,
        id: &str,
        name: &str,
        description: &str,
    ) -> Result<bool, String> {
        self.presets.rename_custom(id, name, description)
    }

    pub(crate) fn duplicate_preset_as_custom(
        &mut self,
        source: &WorkspacePreset,
        new_name: &str,
    ) -> Result<PresetSaveStep, String> {
        let clean_name = new_name.trim();
        let final_name = if clean_name.is_empty() {
            format!("{} (Copy)", source.name)
        } else {
            clean_name.to_owned()
        };
        let saved_id = self.presets.duplicate_as_custom(source, &final_name)?;
        let saved_name = self
            .presets
            .get(&saved_id)
            .map(|p| p.name.clone())
            .unwrap_or(final_name);
        Ok(PresetSaveStep {
            saved_id,
            saved_name,
        })
    }

    pub(crate) fn delete_custom_preset(
        &mut self,
        id: &str,
    ) -> Result<Option<PresetDeleteStep>, String> {
        if !self.presets.delete_custom(id)? {
            return Ok(None);
        }
        let binding_id = format!("preset:{id}");
        let had_binding = self.keymap.is_overridden(&binding_id);
        self.keymap.reset_binding(&binding_id);
        let was_active = self.settings.active_preset == id;
        Ok(Some(PresetDeleteStep {
            deleted_id: id.to_owned(),
            was_active,
            changes: WorkbenchDomainChanges {
                changed: true,
                keymap_changed: had_binding,
                ..WorkbenchDomainChanges::empty()
            },
        }))
    }

    /// Falls back an unavailable/ungranted preset theme without corrupting `baseline.theme_id`
    /// or marking the active preset as user-modified.
    pub(crate) fn fallback_rejected_preset_theme(&mut self, fallback_theme: &str) {
        self.preset_rt
            .fallback_rejected_theme(&mut self.settings, fallback_theme);
    }

    /// Reverts untouched active-preset overrides onto `self.settings` BEFORE disabling offending
    /// theme plugins during `ResetAppearance`, returning any layout/playback transition to restore.
    pub(crate) fn revert_active_preset_for_appearance_reset(&mut self) -> PresetTransition {
        self.pending_startup_preset = None;
        self.pending_startup_open_source = None;
        self.preset_rt
            .revert_untouched_for_appearance_reset(&mut self.settings)
    }

    /// Commits the Graphite appearance reset into `Settings` and `PresetRuntime`,
    /// resetting `active_preset` back to `"default"` without baking non-appearance preset overrides
    /// into `settings.conf`.
    pub(crate) fn finish_appearance_reset(
        &mut self,
        prior_transition: Option<PresetTransition>,
    ) -> WorkbenchDomainChanges {
        self.pending_startup_preset = None;
        self.pending_startup_open_source = None;
        let committed_tr = self
            .preset_rt
            .commit_appearance_reset(&mut self.settings, apply_appearance_reset_defaults);
        let window_resize = prior_transition
            .and_then(|t| t.window_size)
            .or(committed_tr.window_size);
        WorkbenchDomainChanges {
            changed: true,
            theme_changed: true,
            layout_changed: true,
            always_on_top_changed: Some(false),
            window_resize,
            ..WorkbenchDomainChanges::empty()
        }
    }
}
