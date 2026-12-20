//! Reversible personal-baseline runtime (`PresetRuntime`) for sparse `1B+` presets.
//!
//! `settings.conf` always stores the user's clean daily `baseline` plus `active_preset`.
//! Switching away from any preset (built-in, custom, or plugin) restores every untouched
//! field back to `baseline`, while user edits during an active preset update `baseline`
//! directly and detach those fields from the revert mask.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::catalog::SidebarMode;
use crate::player::AspectMode;
use crate::settings::{
    MAX_DIRECTORY_WIDTH, MAX_SPEED, MAX_SUB_BACK_OPACITY, MAX_SUB_BORDER_SIZE, MAX_SUB_POS,
    MAX_SUB_SCALE, MAX_SUB_SHADOW_OFFSET, MIN_DIRECTORY_WIDTH, MIN_SPEED, MIN_SUB_BACK_OPACITY,
    MIN_SUB_BORDER_SIZE, MIN_SUB_POS, MIN_SUB_SCALE, MIN_SUB_SHADOW_OFFSET, Settings,
    sanitize_sub_font,
};

use super::{
    ALL_BITS, PluginPatch, PresetLayout, PresetTransition, WorkspacePreset, copy_masked_fields,
    default_directory_width, field_matches, mask, set_plugin_disabled,
};

/// In-memory revert state tracking fields owned by the currently active preset.
#[derive(Clone, Debug, Default, PartialEq)]
struct PresetRevert {
    initial_mask: u64,
    active_mask: u64,
    applied: Settings,
    previous_layout: PresetLayout,
    had_sidebar_mode: bool,
    had_aspect: bool,
    had_open_source: bool,
    plugin_overrides: BTreeMap<String, bool>,
}

/// A retry is safe for a failed write. An unreadable or unrecovered original
/// stays protected until the profile is loaded again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SaveState {
    Clean,
    Pending,
    Blocked,
}

/// Holds the user's clean daily `baseline` (`settings.conf`) and active revert state.
#[derive(Clone, Debug)]
pub struct PresetRuntime {
    baseline: Settings,
    plugin_capture_baseline: Vec<String>,
    revert: PresetRevert,
    has_active_preset: bool,
    initial_plugins: BTreeMap<String, bool>,
    settings_path: Option<PathBuf>,
    save_state: SaveState,
    observed_plugins: Vec<String>,
}

struct EvaluatedPreset {
    bits: u64,
    had_sidebar_mode: bool,
    sidebar_mode: Option<SidebarMode>,
    window_size: Option<(f32, f32)>,
    had_aspect: bool,
    aspect: Option<AspectMode>,
    speed: Option<f64>,
    had_open_source: bool,
    open_source: Option<(String, String)>,
    plugin_overrides: BTreeMap<String, bool>,
}

fn evaluate_preset(preset: &WorkspacePreset, active: &mut Settings) -> EvaluatedPreset {
    let mut bits = 0u64;
    let mut had_sidebar_mode = false;
    let mut sidebar_mode = None;
    let mut window_size = None;
    let mut had_aspect = false;
    let mut aspect = None;
    let mut speed = None;

    macro_rules! put {
        ($(($opt:expr, $field:ident, $m:ident)),+ $(,)?) => {
            $(if let Some(v) = $opt { active.$field = v; bits |= mask::$m; })+
        };
    }

    if let Some(l) = &preset.layout {
        let clean_theme = l
            .theme_id
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        put! {
            (clean_theme, theme_id, THEME),
            (l.window_frame, window_frame, WINDOW_FRAME),
            (l.dock_style, dock_style, DOCK_STYLE),
            (
                l.dock_precision_controls,
                dock_precision_controls,
                DOCK_PRECISION_CONTROLS
            ),
            (l.fit_window_to_video, fit_window_to_video, FIT_WINDOW),
            (l.directory_side, directory_side, DIR_SIDE),
            (l.directory_open, directory_open, DIR_OPEN),
            (l.photo_filmstrip, photo_filmstrip, FILMSTRIP),
            (l.osd_anchor, osd_anchor, OSD_ANCHOR),
            (l.ui_size, ui_size, UI_SIZE),
        }
        if let Some(pinned) = l.always_on_top {
            active.always_on_top_mode = if pinned {
                crate::settings::AlwaysOnTopMode::Always
            } else {
                crate::settings::AlwaysOnTopMode::Never
            };
            bits |= mask::ON_TOP;
        }
        if let Some(w) = l
            .directory_width
            .filter(|w| w.is_finite())
            .map(|w| w.clamp(MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH))
        {
            active.directory_width = w;
            active.directory_width_auto = false;
            bits |= mask::DIR_WIDTH;
        }
        if let Some(mode) = l.sidebar_mode {
            sidebar_mode = Some(mode);
            had_sidebar_mode = true;
        }
        if let Some((w, h)) = l
            .window_size
            .filter(|(w, h)| w.is_finite() && h.is_finite())
        {
            let (cw, ch) = (w.clamp(480., 7680.), h.clamp(300., 4320.));
            active.window_width = Some(cw);
            active.window_height = Some(ch);
            window_size = Some((cw, ch));
            bits |= mask::WIN_SIZE;
        }
    }

    if let Some(pb) = &preset.playback {
        if let Some(sp) = pb
            .speed
            .filter(|s| s.is_finite())
            .map(|s| s.clamp(MIN_SPEED, MAX_SPEED))
        {
            active.speed = Some(sp);
            speed = Some(sp);
            bits |= mask::SPEED;
        }
        put! {
            (pb.on_eof, on_eof, ON_EOF),
            (
                pb.seek_step
                    .filter(|s| s.is_finite())
                    .map(|s| s.clamp(1.0, 60.0)),
                seek_step,
                SEEK_STEP
            ),
            (
                pb.sub_scale
                    .filter(|s| s.is_finite())
                    .map(|s| s.clamp(MIN_SUB_SCALE, MAX_SUB_SCALE)),
                sub_scale,
                SUB_SCALE
            ),
            (pb.sub_pos.map(|p| p.clamp(MIN_SUB_POS, MAX_SUB_POS)), sub_pos, SUB_POS),
            (pb.sub_font.as_deref().map(sanitize_sub_font), sub_font, SUB_FONT),
            (
                pb.sub_border_size
                    .filter(|v| v.is_finite())
                    .map(|v| v.clamp(MIN_SUB_BORDER_SIZE, MAX_SUB_BORDER_SIZE)),
                sub_border_size,
                SUB_BORDER
            ),
            (
                pb.sub_shadow_offset
                    .filter(|v| v.is_finite())
                    .map(|v| v.clamp(MIN_SUB_SHADOW_OFFSET, MAX_SUB_SHADOW_OFFSET)),
                sub_shadow_offset,
                SUB_SHADOW
            ),
            (
                pb.sub_back_opacity
                    .map(|v| v.clamp(MIN_SUB_BACK_OPACITY, MAX_SUB_BACK_OPACITY)),
                sub_back_opacity,
                SUB_BACK_OPACITY
            ),
            (pb.sub_ass_override, sub_ass_override, SUB_ASS_OVERRIDE),
            (pb.deinterlace, deinterlace, DEINTERLACE),
            (pb.audio_channels, audio_channels, AUDIO_CHANNELS),
            (pb.audio_eq_preset, audio_eq_preset, AUDIO_EQ),
            (pb.volume_boost, volume_boost, VOLUME_BOOST),
            (pb.audio_pitch_correction, audio_pitch_correction, AUDIO_PITCH),
            (pb.photo_default, photo_default, PHOTO_DEFAULT),
            (pb.single_click_pause, single_click_pause, SINGLE_CLICK_PAUSE),
        }
        if let Some(a) = pb.aspect {
            aspect = Some(a);
            had_aspect = true;
        }
    }

    let mut plugin_overrides = BTreeMap::new();
    // Plugin-origin presets are structurally forbidden from enabling/disabling other plugins.
    if !preset.is_plugin()
        && let Some(pl) = &preset.plugins
    {
        for id in &pl.enable_plugins {
            if !id.trim().is_empty() {
                set_plugin_disabled(&mut active.disabled_plugins, id, false);
                plugin_overrides.insert(id.clone(), false);
            }
        }
        for id in &pl.disable_plugins {
            if !id.trim().is_empty() {
                set_plugin_disabled(&mut active.disabled_plugins, id, true);
                plugin_overrides.insert(id.clone(), true);
            }
        }
    }

    let open_source = preset.open_source.clone();
    let had_open_source = open_source.is_some();

    EvaluatedPreset {
        bits,
        had_sidebar_mode,
        sidebar_mode,
        window_size,
        had_aspect,
        aspect,
        speed,
        had_open_source,
        open_source,
        plugin_overrides,
    }
}

impl PresetRuntime {
    pub fn new(
        baseline: Settings,
        settings_path: Option<PathBuf>,
        settings_write_blocked: bool,
    ) -> Self {
        let observed = baseline.disabled_plugins.clone();
        Self {
            plugin_capture_baseline: observed.clone(),
            baseline,
            revert: PresetRevert::default(),
            has_active_preset: false,
            initial_plugins: BTreeMap::new(),
            settings_path,
            save_state: if settings_write_blocked {
                SaveState::Blocked
            } else {
                SaveState::Clean
            },
            observed_plugins: observed,
        }
    }

    pub fn baseline(&self) -> &Settings {
        &self.baseline
    }

    /// Synchronizes the clean personal baseline and active-preset revert state from a sibling
    /// window without writing to disk, aligning window-local fields (`directory_open`,
    /// `always_on_top`, `window_width`/`window_height`, `speed`) to `local_active_settings` so
    /// subsequent edits in this window never bake temporary preset overrides into `settings.conf`
    /// and switching back to `"default"` reverts cleanly.
    pub fn sync_external_runtime(&mut self, source: &Self, local_active_settings: &Settings) {
        if self.settings_path == source.settings_path && !self.is_settings_write_blocked() {
            self.save_state = source.save_state;
        }
        self.baseline = source.baseline.clone();
        self.plugin_capture_baseline = source.plugin_capture_baseline.clone();
        self.observed_plugins = source.observed_plugins.clone();
        self.has_active_preset = source.has_active_preset;
        self.initial_plugins = source.initial_plugins.clone();
        self.revert = source.revert.clone();
        if self.has_active_preset {
            if self.revert.active_mask & mask::DIR_OPEN != 0 {
                self.revert.applied.directory_open = local_active_settings.directory_open;
            }
            if self.revert.active_mask & mask::ON_TOP != 0 {
                self.revert.applied.always_on_top_mode = local_active_settings.always_on_top_mode;
            }
            if self.revert.active_mask & mask::WIN_SIZE != 0 {
                self.revert.applied.window_width = local_active_settings.window_width;
                self.revert.applied.window_height = local_active_settings.window_height;
            }
            if self.revert.active_mask & mask::SPEED != 0 {
                self.revert.applied.speed = local_active_settings.speed;
            }
        }
    }

    /// Applies shutdown-only session metrics (`volume`, `speed`, and optional window
    /// geometry/mode) directly onto the clean baseline and persists without letting
    /// window-local toggles (`always_on_top`, `directory_open`) clobber peer edits.
    pub fn commit_shutdown_fields(&mut self, apply: impl FnOnce(&mut Settings)) {
        let mut next = self.baseline.clone();
        apply(&mut next);
        if self.baseline != next || self.settings_save_pending() {
            self.baseline = next;
            self.persist_baseline();
        }
    }

    pub fn is_settings_write_blocked(&self) -> bool {
        self.save_state == SaveState::Blocked
    }

    pub fn settings_path(&self) -> Option<&Path> {
        self.settings_path.as_deref()
    }

    pub fn settings_save_pending(&self) -> bool {
        self.save_state == SaveState::Pending
    }

    pub fn block_settings_writes(&mut self) {
        self.save_state = SaveState::Blocked;
    }

    /// Persist only the clean personal baseline, never an active preset's overrides.
    pub fn retry_settings_save(&mut self) -> bool {
        if !self.settings_save_pending() {
            return false;
        }
        self.persist_baseline();
        self.save_state == SaveState::Clean
    }

    pub fn has_active_preset(&self) -> bool {
        self.has_active_preset
    }

    /// Returns `true` while the active preset still owns `theme_id` (not yet overridden by user).
    pub fn owns_theme(&self, active_settings: &Settings) -> bool {
        self.has_active_preset
            && (self.revert.active_mask & mask::THEME) != 0
            && field_matches(mask::THEME, active_settings, &self.revert.applied)
    }

    /// Returns `true` while the active preset still owns `window_width`/`window_height`.
    pub fn owns_window_size(&self) -> bool {
        self.has_active_preset && (self.revert.active_mask & mask::WIN_SIZE) != 0
    }

    /// Returns `true` while the active preset still owns playback `speed`.
    pub fn owns_speed(&self) -> bool {
        self.has_active_preset && (self.revert.active_mask & mask::SPEED) != 0
    }

    /// Replaces the personal baseline once all selected backup sections were saved.
    pub fn reset_baseline_from_import(&mut self, imported: &Settings) {
        self.save_state = SaveState::Clean;
        self.baseline = imported.clone();
        self.plugin_capture_baseline = imported.disabled_plugins.clone();
        self.observed_plugins = imported.disabled_plugins.clone();
        self.revert = PresetRevert::default();
        self.has_active_preset = false;
        self.initial_plugins.clear();
    }

    /// Resets `active_preset` to `"default"` on both `active_settings` and `baseline` and persists.
    pub fn reset_active_preset_to_default(&mut self, active_settings: &mut Settings) {
        active_settings.active_preset = "default".into();
        self.baseline.active_preset = "default".into();
        self.revert = PresetRevert::default();
        self.has_active_preset = false;
        self.initial_plugins.clear();
        self.persist_baseline();
    }

    /// Falls back an unavailable/ungranted preset theme without corrupting `baseline.theme_id`
    /// or falsely marking the active preset as user-modified.
    pub fn fallback_rejected_theme(
        &mut self,
        active_settings: &mut Settings,
        fallback_theme: &str,
    ) {
        active_settings.theme_id = fallback_theme.to_owned();
        if self.has_active_preset {
            if fallback_theme == self.baseline.theme_id {
                self.revert.active_mask &= !mask::THEME;
                self.revert.initial_mask &= !mask::THEME;
            }
            self.revert.applied.theme_id = fallback_theme.to_owned();
        }
    }

    /// Replays a persisted non-default preset onto `active_settings` during cold startup
    /// without rewriting `settings.conf`.
    pub fn apply_startup_preset(
        &mut self,
        preset: &WorkspacePreset,
        active_settings: &mut Settings,
        initial_layout: PresetLayout,
    ) -> PresetTransition {
        if preset.id == "default" {
            active_settings.active_preset = "default".into();
            return PresetTransition::default();
        }
        let eval = evaluate_preset(preset, active_settings);
        active_settings.active_preset = preset.id.clone();
        self.baseline.active_preset = preset.id.clone();
        self.plugin_capture_baseline = self.baseline.disabled_plugins.clone();
        self.observed_plugins = active_settings.disabled_plugins.clone();
        self.initial_plugins = eval.plugin_overrides.clone();
        self.has_active_preset = true;
        self.revert = PresetRevert {
            initial_mask: eval.bits,
            active_mask: eval.bits,
            applied: active_settings.clone(),
            previous_layout: initial_layout,
            had_sidebar_mode: eval.had_sidebar_mode,
            had_aspect: eval.had_aspect,
            had_open_source: eval.had_open_source,
            plugin_overrides: eval.plugin_overrides.clone(),
        };
        let (enable_plugins, disable_plugins) = split_plugin_overrides(&eval.plugin_overrides);
        PresetTransition {
            sidebar_mode: eval.sidebar_mode,
            window_size: eval.window_size,
            speed: eval.speed,
            aspect: eval.aspect,
            open_source: eval.open_source,
            restore_local_source: false,
            enable_plugins,
            disable_plugins,
        }
    }

    fn revert_active_preset(
        &mut self,
        active_settings: &mut Settings,
        record_plugin_deltas: bool,
    ) -> PresetTransition {
        let mut transition = PresetTransition::default();
        if !self.has_active_preset {
            return transition;
        }
        let mut revert_bits = 0u64;
        for &bit in ALL_BITS {
            if self.revert.active_mask & bit != 0
                && field_matches(bit, active_settings, &self.revert.applied)
            {
                revert_bits |= bit;
            }
        }
        copy_masked_fields(revert_bits, active_settings, &self.baseline);
        if revert_bits & mask::WIN_SIZE != 0 {
            transition.window_size = self
                .revert
                .previous_layout
                .window_size
                .or_else(|| self.baseline.window_width.zip(self.baseline.window_height));
        }
        if revert_bits & mask::SPEED != 0 {
            let prev_speed = self.revert.previous_layout.speed;
            transition.speed = (prev_speed.is_finite() && prev_speed > 0.0)
                .then_some(prev_speed)
                .or(self.baseline.speed);
        }
        if self.revert.had_sidebar_mode {
            transition.sidebar_mode = Some(self.revert.previous_layout.sidebar_mode);
        }
        if self.revert.had_aspect {
            transition.aspect = Some(self.revert.previous_layout.aspect);
        }
        if self.revert.had_open_source {
            if let Some(prev_src) = self.revert.previous_layout.active_source.clone() {
                transition.open_source = Some(prev_src);
            } else {
                transition.restore_local_source = true;
            }
        }
        for (pid, &forced_disabled) in &self.revert.plugin_overrides {
            if active_settings.disabled_plugins.contains(pid) == forced_disabled {
                let base_disabled = self.baseline.disabled_plugins.contains(pid);
                set_plugin_disabled(&mut active_settings.disabled_plugins, pid, base_disabled);
                if record_plugin_deltas {
                    if base_disabled {
                        transition.disable_plugins.push(pid.clone());
                    } else {
                        transition.enable_plugins.push(pid.clone());
                    }
                }
            }
        }
        self.revert = PresetRevert::default();
        self.has_active_preset = false;
        self.initial_plugins.clear();
        transition
    }

    /// Switches from the current preset (if any) to `target_id` / `target`:
    /// reverts untouched fields owned by the prior preset back to `baseline`,
    /// applies the new preset's sparse patches, and persists only `baseline` + `active_preset`.
    pub fn switch_to_preset(
        &mut self,
        target_id: &str,
        target: Option<&WorkspacePreset>,
        active_settings: &mut Settings,
        current_layout: PresetLayout,
    ) -> PresetTransition {
        let prev_layout_for_next = if self.has_active_preset {
            self.revert.previous_layout.clone()
        } else {
            current_layout
        };

        // 1. Revert active fields owned by the outgoing preset.
        let mut transition = self.revert_active_preset(active_settings, true);

        // 2. Apply incoming preset if not `"default"`.
        if target_id == "default" || target.is_none() {
            active_settings.active_preset = "default".into();
            self.baseline.active_preset = "default".into();
            self.plugin_capture_baseline = self.baseline.disabled_plugins.clone();
            self.observed_plugins = active_settings.disabled_plugins.clone();
            self.persist_baseline();
            return transition;
        }

        let preset = target.expect("checked is_some above");
        let eval = evaluate_preset(preset, active_settings);
        active_settings.active_preset = target_id.to_owned();
        self.baseline.active_preset = target_id.to_owned();
        self.plugin_capture_baseline = self.baseline.disabled_plugins.clone();
        self.observed_plugins = active_settings.disabled_plugins.clone();
        self.initial_plugins = eval.plugin_overrides.clone();
        self.has_active_preset = true;
        self.revert = PresetRevert {
            initial_mask: eval.bits,
            active_mask: eval.bits,
            applied: active_settings.clone(),
            previous_layout: prev_layout_for_next,
            had_sidebar_mode: eval.had_sidebar_mode,
            had_aspect: eval.had_aspect,
            had_open_source: eval.had_open_source,
            plugin_overrides: eval.plugin_overrides.clone(),
        };

        if eval.sidebar_mode.is_some() {
            transition.sidebar_mode = eval.sidebar_mode;
        }
        if eval.window_size.is_some() {
            transition.window_size = eval.window_size;
        }
        if eval.speed.is_some() {
            transition.speed = eval.speed;
        }
        if eval.aspect.is_some() {
            transition.aspect = eval.aspect;
        }
        if eval.open_source.is_some() {
            transition.open_source = eval.open_source;
            transition.restore_local_source = false;
        }
        let (en, dis) = split_plugin_overrides(&eval.plugin_overrides);
        for id in en {
            transition.disable_plugins.retain(|x| x != &id);
            if !transition.enable_plugins.contains(&id) {
                transition.enable_plugins.push(id);
            }
        }
        for id in dis {
            transition.enable_plugins.retain(|x| x != &id);
            if !transition.disable_plugins.contains(&id) {
                transition.disable_plugins.push(id);
            }
        }
        self.persist_baseline();
        transition
    }

    /// Re-syncs the active revert snapshot after updating the currently active custom preset
    /// so `is_modified()` clears immediately.
    pub fn sync_updated_active_preset(
        &mut self,
        updated: &WorkspacePreset,
        active_settings: &Settings,
    ) {
        if !self.has_active_preset || active_settings.active_preset != updated.id {
            return;
        }
        let mut probe = self.baseline.clone();
        let eval = evaluate_preset(updated, &mut probe);
        self.revert.initial_mask = eval.bits;
        self.revert.active_mask = eval.bits;
        self.revert.applied = active_settings.clone();
        self.revert.had_sidebar_mode = eval.had_sidebar_mode;
        self.revert.had_aspect = eval.had_aspect;
        self.revert.had_open_source = eval.had_open_source;
        self.revert.plugin_overrides = eval.plugin_overrides.clone();
        self.initial_plugins = eval.plugin_overrides;
        self.observed_plugins = active_settings.disabled_plugins.clone();
    }

    /// Records a user-initiated edit to `active_settings`, updating `baseline` for any fields
    /// NOT still held by the active preset (and detaching user-modified fields from revert).
    pub fn record_user_edit(&mut self, active_settings: &Settings) {
        self.record_user_edit_with_forced(active_settings, None);
    }

    /// Variant that explicitly marks `forced_plugin` as user-toggled (e.g. from Settings → Plugins).
    pub fn record_user_edit_with_forced(
        &mut self,
        active_settings: &Settings,
        forced_plugin: Option<&str>,
    ) {
        let mut next = active_settings.clone();
        next.active_preset.clone_from(&self.baseline.active_preset);
        let mut keep_mask = 0u64;
        for &bit in ALL_BITS {
            if self.revert.active_mask & bit != 0 {
                if field_matches(bit, active_settings, &self.revert.applied) {
                    keep_mask |= bit;
                } else {
                    self.revert.active_mask &= !bit;
                }
            }
        }
        copy_masked_fields(keep_mask, &mut next, &self.baseline);

        let all_ids: BTreeSet<String> = self
            .baseline
            .disabled_plugins
            .iter()
            .chain(&active_settings.disabled_plugins)
            .chain(&self.observed_plugins)
            .chain(self.revert.plugin_overrides.keys())
            .cloned()
            .chain(forced_plugin.map(str::to_owned))
            .collect();
        next.disabled_plugins
            .clone_from(&self.baseline.disabled_plugins);
        for id in all_ids {
            let dis = active_settings.disabled_plugins.contains(&id);
            if forced_plugin != Some(id.as_str()) && dis == self.observed_plugins.contains(&id) {
                continue;
            }
            match self.revert.plugin_overrides.get(&id).copied() {
                None => set_plugin_disabled(&mut next.disabled_plugins, &id, dis),
                Some(forced) if forced != dis => {
                    set_plugin_disabled(&mut next.disabled_plugins, &id, dis);
                    self.revert.plugin_overrides.remove(&id);
                }
                Some(_) => {}
            }
        }
        self.observed_plugins
            .clone_from(&active_settings.disabled_plugins);
        let changed = self.baseline != next;
        self.baseline = next;
        if changed || self.settings_save_pending() {
            self.persist_baseline();
        }
    }

    /// Reverts untouched active-preset overrides onto `active_settings` BEFORE `ResetAppearance`
    /// disables offending theme plugins and applies Graphite defaults, so non-appearance preset
    /// fields (`window_size`, `seek_step`, `sub_scale`, `on_eof`, `volume_boost`, etc.) are never
    /// baked into `settings.conf`.
    pub fn revert_untouched_for_appearance_reset(
        &mut self,
        active_settings: &mut Settings,
    ) -> PresetTransition {
        self.revert_active_preset(active_settings, false)
    }

    /// Clears `active_preset` to `"default"` and commits the appearance-reset defaults onto
    /// `baseline` without baking any untouched non-appearance preset overrides into `settings.conf`.
    pub fn commit_appearance_reset(
        &mut self,
        active_settings: &mut Settings,
        apply_appearance_defaults: impl FnOnce(&mut Settings),
    ) -> PresetTransition {
        let transition = self.revert_untouched_for_appearance_reset(active_settings);
        apply_appearance_defaults(active_settings);
        active_settings.active_preset = "default".into();
        self.revert = PresetRevert::default();
        self.has_active_preset = false;
        self.initial_plugins.clear();
        self.baseline = active_settings.clone();
        self.plugin_capture_baseline = self.baseline.disabled_plugins.clone();
        self.observed_plugins = self.baseline.disabled_plugins.clone();
        self.persist_baseline();
        transition
    }

    pub(super) fn capture_plugin_patch_for(
        &self,
        active: &Settings,
        target_existing: Option<&WorkspacePreset>,
    ) -> PluginPatch {
        let baseline = &self.plugin_capture_baseline;
        let disabled = &active.disabled_plugins;
        let mut patch = PluginPatch {
            enable_plugins: baseline
                .iter()
                .filter(|id| !disabled.contains(id))
                .cloned()
                .collect(),
            disable_plugins: disabled
                .iter()
                .filter(|id| !baseline.contains(id))
                .cloned()
                .collect(),
        };

        let is_active_target =
            target_existing.is_none_or(|existing| existing.id == active.active_preset);
        if is_active_target {
            for (id, &forced_disabled) in &self.initial_plugins {
                if forced_disabled == disabled.contains(id)
                    && forced_disabled == baseline.contains(id)
                {
                    if forced_disabled {
                        patch.disable_plugins.push(id.clone());
                    } else {
                        patch.enable_plugins.push(id.clone());
                    }
                }
            }
        } else if let Some(prev_pl) = target_existing.and_then(|p| p.plugins.as_ref()) {
            let en = prev_pl.enable_plugins.iter().map(|id| (id, false));
            for (id, forced_disabled) in
                en.chain(prev_pl.disable_plugins.iter().map(|id| (id, true)))
            {
                if forced_disabled == disabled.contains(id)
                    && forced_disabled == baseline.contains(id)
                {
                    if forced_disabled {
                        patch.disable_plugins.push(id.clone());
                    } else {
                        patch.enable_plugins.push(id.clone());
                    }
                }
            }
        }
        patch.enable_plugins.sort();
        patch.enable_plugins.dedup();
        patch.disable_plugins.sort();
        patch.disable_plugins.dedup();
        patch
    }

    /// Returns `true` when a non-default preset is active and at least one field owned by it
    /// has since been manually edited by the user.
    pub fn is_modified(&self, active_settings: &Settings) -> bool {
        self.has_active_preset
            && (self.revert.active_mask != self.revert.initial_mask
                || ALL_BITS.iter().any(|&bit| {
                    self.revert.initial_mask & bit != 0
                        && !field_matches(bit, active_settings, &self.revert.applied)
                })
                || self
                    .initial_plugins
                    .iter()
                    .any(|(id, &dis)| active_settings.disabled_plugins.contains(id) != dis))
    }

    fn persist_baseline(&mut self) {
        if self.is_settings_write_blocked() {
            return;
        }
        let Some(ref path) = self.settings_path else {
            return;
        };
        let mut to_save = self.baseline.clone();
        if !to_save.directory_width.is_finite() {
            to_save.directory_width = default_directory_width();
        }
        self.save_state = match to_save.save_to(path) {
            Ok(()) => SaveState::Clean,
            Err(e) => {
                log::error!("could not save settings.conf: {e}");
                if e.kind() == std::io::ErrorKind::InvalidData {
                    SaveState::Blocked
                } else {
                    SaveState::Pending
                }
            }
        };
    }
}

fn split_plugin_overrides(overrides: &BTreeMap<String, bool>) -> (Vec<String>, Vec<String>) {
    let mut enable = Vec::new();
    let mut disable = Vec::new();
    for (id, &disabled) in overrides {
        if disabled {
            disable.push(id.clone());
        } else {
            enable.push(id.clone());
        }
    }
    (enable, disable)
}
