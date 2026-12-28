//! Reversible personal-baseline runtime (`PresetRuntime`) for sparse `1B+` presets.
//!
//! `settings.conf` always stores the user's clean daily `baseline` plus `active_preset`.
//! Switching away from any preset (built-in, custom, or plugin) restores every untouched
//! field back to `baseline`, while user edits during an active preset update `baseline`
//! directly and detach those fields from the revert mask.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::settings::{
    AlwaysOnTopMode, MAX_DIRECTORY_WIDTH, MAX_SPEED, MAX_SUB_BACK_OPACITY, MAX_SUB_BORDER_SIZE,
    MAX_SUB_POS, MAX_SUB_SCALE, MAX_SUB_SHADOW_OFFSET, MIN_DIRECTORY_WIDTH, MIN_SPEED,
    MIN_SUB_BACK_OPACITY, MIN_SUB_BORDER_SIZE, MIN_SUB_POS, MIN_SUB_SCALE, MIN_SUB_SHADOW_OFFSET,
    Settings, sanitize_font_name,
};
use crate::write_guard::{WriteBlock, WriteGuard};

use super::{
    ALL_BITS, PluginPatch, PresetLayout, PresetTransition, WorkspacePreset, copy_masked_fields,
    field_matches, mask, opt_f32_matches, set_plugin_disabled,
};

const WINDOW_LOCAL_BITS: [u64; 3] = [mask::DIR_OPEN, mask::ON_TOP, mask::WIN_SIZE];
const WINDOW_LOCAL_MASK: u64 = mask::DIR_OPEN | mask::ON_TOP | mask::WIN_SIZE;

impl PresetTransition {
    /// Saving the current workspace can remove a rollback effect, but can't
    /// apply a new one to the current window. Size is tracked by WIN_SIZE.
    fn retain_layout_changes(&mut self, applied: &Self) {
        self.sidebar_mode = applied.sidebar_mode.and(self.sidebar_mode);
        self.aspect = applied.aspect.and(self.aspect);
        self.speed = applied.speed.and(self.speed);
        if applied.open_source.is_none() {
            self.open_source = None;
            self.restore_local_source = false;
        }
    }
}

/// Revert and modification tracking for the current preset only.
#[derive(Clone, Debug, PartialEq)]
struct ActivePresetRevert {
    initial_mask: u64,
    active_mask: u64,
    applied: Settings,
    rollback: PresetTransition,
    previous_directory_open: bool,
    previous_pin: AlwaysOnTopMode,
    initial_plugins: BTreeMap<String, bool>,
    plugin_overrides: BTreeMap<String, bool>,
}

/// When to write an accepted preference edit to disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistMode {
    Immediate,
    /// Update the baseline now and let the caller debounce high-frequency edits.
    Deferred,
}

/// Holds the user's clean daily `baseline` (`settings.conf`) and active revert state.
#[derive(Clone, Debug)]
pub struct PresetRuntime {
    baseline: Arc<Settings>,
    // Compare local edits against the last accepted local values, never against a
    // sibling's merged disk image. Clean windows and snapshots share both references.
    saved_baseline: Arc<Settings>,
    plugin_capture_baseline: Vec<String>,
    active: Option<ActivePresetRevert>,
    /// A peer retired the preset without resizing this window. Exclude that
    /// temporary size from shutdown persistence until the user resizes.
    retired_window_size: Option<(f32, f32)>,
    settings_path: Option<PathBuf>,
    write_guard: WriteGuard,
    save_pending: bool,
    deferred_save_dirty: bool,
}

struct EvaluatedPreset {
    bits: u64,
    changes: PresetTransition,
    plugin_overrides: BTreeMap<String, bool>,
}

fn evaluate_preset(preset: &WorkspacePreset, active: &mut Settings) -> EvaluatedPreset {
    let mut bits = 0u64;
    let mut changes = PresetTransition::default();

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
            (l.always_on_top, always_on_top_mode, ON_TOP),
            (l.photo_filmstrip, photo_filmstrip, FILMSTRIP),
            (l.osd_anchor, osd_anchor, OSD_ANCHOR),
            (l.ui_size, ui_size, UI_SIZE),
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
        changes.sidebar_mode = l.sidebar_mode;
        if let Some((w, h)) = l
            .window_size
            .filter(|(w, h)| w.is_finite() && h.is_finite())
        {
            let (cw, ch) = (w.clamp(480., 7680.), h.clamp(300., 4320.));
            active.window_width = Some(cw);
            active.window_height = Some(ch);
            changes.window_size = Some((cw, ch));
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
            changes.speed = Some(sp);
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
            (pb.sub_font.as_deref().map(sanitize_font_name), sub_font, SUB_FONT),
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
        changes.aspect = pb.aspect;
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

    changes.open_source = preset.open_source.clone();
    EvaluatedPreset {
        bits,
        changes,
        plugin_overrides,
    }
}

impl PresetRuntime {
    pub fn new(
        baseline: Settings,
        settings_path: Option<PathBuf>,
        write_block: WriteBlock,
    ) -> Self {
        let baseline = Arc::new(baseline);
        Self {
            plugin_capture_baseline: baseline.disabled_plugins.clone(),
            saved_baseline: baseline.clone(),
            baseline,
            active: None,
            retired_window_size: None,
            settings_path,
            write_guard: WriteGuard::new(write_block),
            save_pending: false,
            deferred_save_dirty: false,
        }
    }

    pub fn baseline(&self) -> &Settings {
        &self.baseline
    }

    /// Last accepted values. Pending edits and failed saves do not advance this snapshot.
    pub fn saved_baseline(&self) -> &Arc<Settings> {
        &self.saved_baseline
    }

    /// A secondary window starts with the effective preset but has no previous
    /// browser, source, aspect or live playback state to restore from its donor.
    pub fn for_secondary_window(&self, settings: &Settings) -> Self {
        let mut runtime = self.clone();
        if let Some(active) = &mut runtime.active {
            active.rollback = PresetTransition {
                window_size: self.baseline.window_width.zip(self.baseline.window_height),
                speed: (active.active_mask & mask::SPEED != 0)
                    .then_some(self.baseline.speed.unwrap_or(1.0)),
                ..PresetTransition::default()
            };
            active.previous_directory_open = settings.directory_open;
            active.previous_pin = settings.always_on_top_mode;
            // Starting unpinned is local initialization, not an edit of the donor.
            for bit in WINDOW_LOCAL_BITS {
                if !field_matches(bit, settings, &active.applied) {
                    active.active_mask &= !bit;
                }
            }
            active.initial_mask = (active.initial_mask & !WINDOW_LOCAL_MASK)
                | (active.active_mask & WINDOW_LOCAL_MASK);
        }
        runtime
    }

    /// Accepts the clean baseline and shared preset state without writing to disk.
    /// Keep the rollback for live layout and window-specific settings (`directory_open`, `always_on_top`,
    /// width and height) local, so a sibling's geometry or source cannot leak in.
    pub fn sync_external_runtime(&mut self, source: &Self, local_active_settings: &Settings) {
        if self.settings_path == source.settings_path {
            self.merge_settings_write_guard(&source.write_guard);
            if !self.write_guard.is_blocked() {
                self.save_pending = source.save_pending;
                self.deferred_save_dirty = source.deferred_save_dirty;
            }
        }
        let prev_local_speed = self.baseline.speed.or(source.baseline.speed).unwrap_or(1.0);
        let same_preset = self.baseline.active_preset == source.baseline.active_preset;
        self.baseline = source.baseline.clone();
        self.saved_baseline = source.saved_baseline.clone();
        self.plugin_capture_baseline = source.plugin_capture_baseline.clone();

        // A remote switch applies no local layout. Retire the old revert state
        // even on a direct switch between two non-default presets.
        if (!same_preset || source.active.is_none())
            && let Some(previous) = self.active.take()
            && previous.active_mask & mask::WIN_SIZE != 0
        {
            self.retired_window_size = previous
                .applied
                .window_width
                .zip(previous.applied.window_height);
        }
        let Some(src) = &source.active else {
            return;
        };
        if let Some(local) = &mut self.active {
            // Keep the original local claims separately from the ones the user
            // has released. A peer's unrelated edit must not clear "Modified".
            local.initial_mask =
                (local.initial_mask & WINDOW_LOCAL_MASK) | (src.initial_mask & !WINDOW_LOCAL_MASK);
            local.active_mask =
                (local.active_mask & WINDOW_LOCAL_MASK) | (src.active_mask & !WINDOW_LOCAL_MASK);
            copy_masked_fields(!WINDOW_LOCAL_MASK, &mut local.applied, &src.applied);
            local.initial_plugins.clone_from(&src.initial_plugins);
            local.plugin_overrides.clone_from(&src.plugin_overrides);
        } else {
            self.active = Some(ActivePresetRevert {
                initial_mask: src.initial_mask & !WINDOW_LOCAL_MASK,
                active_mask: src.active_mask & !WINDOW_LOCAL_MASK,
                applied: src.applied.clone(),
                rollback: PresetTransition {
                    speed: (src.active_mask & mask::SPEED != 0).then_some(prev_local_speed),
                    ..PresetTransition::default()
                },
                previous_directory_open: local_active_settings.directory_open,
                previous_pin: local_active_settings.always_on_top_mode,
                initial_plugins: src.initial_plugins.clone(),
                plugin_overrides: src.plugin_overrides.clone(),
            });
        }
    }

    /// Applies shutdown-only fields (optional window geometry/mode) directly onto
    /// the clean baseline and flushes any pending deferred or failed save without
    /// letting window-local toggles (`always_on_top`, `directory_open`) clobber peer edits.
    pub fn commit_shutdown_fields(&mut self, apply: impl FnOnce(&mut Settings)) {
        let mut next = self.baseline.clone();
        apply(Arc::make_mut(&mut next));
        if self.baseline != next || self.has_deferred_save() || self.settings_save_pending() {
            self.baseline = next;
            self.persist_baseline();
        }
    }

    pub fn is_settings_write_blocked(&self) -> bool {
        self.write_guard.is_blocked()
    }

    pub fn has_restore_conflict(&self) -> bool {
        self.write_guard.has_restore_conflict()
    }

    pub fn settings_path(&self) -> Option<&Path> {
        self.settings_path.as_deref()
    }

    pub fn settings_save_pending(&self) -> bool {
        !self.write_guard.is_blocked() && self.save_pending
    }

    /// Returns `true` when deferred high-frequency user edits (such as volume dragging
    /// or speed key-repeat) have updated `baseline` in memory and await a debounced disk flush.
    /// Distinct from [`Self::settings_save_pending`], which signals an actual disk write failure.
    pub fn has_deferred_save(&self) -> bool {
        !self.write_guard.is_blocked() && self.deferred_save_dirty
    }

    /// Flushes any pending deferred baseline edits (or failed retry) to `settings.conf`.
    /// Returns `true` when a flush ran and completed cleanly without write errors.
    pub fn flush_deferred_save(&mut self) -> bool {
        if !self.has_deferred_save() && !self.settings_save_pending() {
            return false;
        }
        self.persist_baseline();
        !self.write_guard.is_blocked() && !self.save_pending && !self.deferred_save_dirty
    }

    /// A failed read after a portable copy must fence writes without replacing
    /// the live preferences or downgrading a pending restore conflict.
    pub fn merge_settings_write_guard(&mut self, source: &WriteGuard) {
        self.write_guard.merge_from(source);
        if self.write_guard.is_blocked() {
            self.save_pending = false;
            self.deferred_save_dirty = false;
        }
    }

    pub fn block_settings_writes(&mut self) {
        self.write_guard.mark_restore_conflict();
        self.save_pending = false;
        self.deferred_save_dirty = false;
    }

    /// Persist only the clean personal baseline, never an active preset's overrides.
    pub fn retry_settings_save(&mut self) -> bool {
        if !self.settings_save_pending() {
            return false;
        }
        self.persist_baseline();
        !self.write_guard.is_blocked() && !self.save_pending
    }

    /// Returns `true` while the active preset still owns `theme_id` (not yet overridden by user).
    pub fn owns_theme(&self, active_settings: &Settings) -> bool {
        self.active.as_ref().is_some_and(|active| {
            (active.active_mask & mask::THEME) != 0
                && field_matches(mask::THEME, active_settings, &active.applied)
        })
    }

    /// Returns `true` while the active preset still owns `window_width`/`window_height`.
    pub fn owns_window_size(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.active_mask & mask::WIN_SIZE != 0)
    }

    /// A peer reverting the preset releases automatic sizing, but the unchanged
    /// temporary dimensions still must not replace the user's remembered size.
    pub fn can_remember_window_size(&self, (width, height): (f32, f32)) -> bool {
        !self.owns_window_size()
            && !self.retired_window_size.is_some_and(|(w, h)| {
                opt_f32_matches(Some(w), Some(width), 1.0)
                    && opt_f32_matches(Some(h), Some(height), 1.0)
            })
    }

    /// Replaces the personal baseline once all selected backup sections were saved.
    /// Keeps `WriteBlock::RestoreConflict` armed if a restore journal is still pending.
    pub fn reset_baseline_from_import(&mut self, imported: &Settings) {
        let restore_pending = self
            .settings_path
            .as_deref()
            .is_some_and(crate::profile_restore::is_restore_pending);
        if restore_pending {
            self.write_guard.mark_restore_conflict();
        } else {
            self.write_guard.clear();
        }
        self.save_pending = false;
        self.deferred_save_dirty = false;
        self.baseline = Arc::new(imported.clone());
        self.saved_baseline = self.baseline.clone();
        self.plugin_capture_baseline = imported.disabled_plugins.clone();
        self.active = None;
        self.retired_window_size = None;
    }

    fn select(&mut self, active_settings: &mut Settings, id: &str) {
        id.clone_into(&mut active_settings.active_preset);
        if self.baseline.active_preset != id {
            id.clone_into(&mut Arc::make_mut(&mut self.baseline).active_preset);
        }
    }

    /// Resets `active_preset` to `"default"` on both `active_settings` and `baseline` and persists.
    pub fn reset_active_preset_to_default(&mut self, active_settings: &mut Settings) {
        self.select(active_settings, "default");
        self.active = None;
        self.retired_window_size = None;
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
        if let Some(active) = &mut self.active {
            if fallback_theme == self.baseline.theme_id {
                active.active_mask &= !mask::THEME;
                active.initial_mask &= !mask::THEME;
            }
            active.applied.theme_id = fallback_theme.to_owned();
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
            self.select(active_settings, "default");
            return PresetTransition::default();
        }
        self.apply_preset(&preset.id, preset, active_settings, initial_layout)
    }

    fn apply_preset(
        &mut self,
        id: &str,
        preset: &WorkspacePreset,
        active_settings: &mut Settings,
        previous_layout: PresetLayout,
    ) -> PresetTransition {
        let previous_directory_open = active_settings.directory_open;
        let previous_pin = active_settings.always_on_top_mode;
        let mut eval = evaluate_preset(preset, active_settings);
        let speed = previous_layout.speed;
        let mut rollback = PresetTransition {
            sidebar_mode: Some(previous_layout.sidebar_mode),
            aspect: Some(previous_layout.aspect),
            speed: (speed.is_finite() && speed > 0.0)
                .then_some(speed)
                .or(self.baseline.speed),
            window_size: previous_layout.window_size,
            restore_local_source: previous_layout.active_source.is_none(),
            open_source: previous_layout.active_source,
            ..PresetTransition::default()
        };
        rollback.retain_layout_changes(&eval.changes);
        self.select(active_settings, id);
        self.plugin_capture_baseline = self.baseline.disabled_plugins.clone();
        (eval.changes.enable_plugins, eval.changes.disable_plugins) =
            split_plugin_overrides(&eval.plugin_overrides);
        self.active = Some(ActivePresetRevert {
            initial_mask: eval.bits,
            active_mask: eval.bits,
            applied: active_settings.clone(),
            rollback,
            previous_directory_open,
            previous_pin,
            initial_plugins: eval.plugin_overrides.clone(),
            plugin_overrides: eval.plugin_overrides,
        });
        eval.changes
    }

    fn revert_active_preset(
        &mut self,
        active_settings: &mut Settings,
        record_plugin_deltas: bool,
    ) -> PresetTransition {
        let Some(active) = self.active.take() else {
            return PresetTransition::default();
        };
        let mut transition = active.rollback;
        let mut revert_bits = 0u64;
        for &bit in ALL_BITS {
            if active.active_mask & bit != 0 && field_matches(bit, active_settings, &active.applied)
            {
                revert_bits |= bit;
            }
        }
        copy_masked_fields(
            revert_bits & !(mask::DIR_OPEN | mask::ON_TOP),
            active_settings,
            &self.baseline,
        );
        if revert_bits & mask::DIR_OPEN != 0 {
            active_settings.directory_open = active.previous_directory_open;
        }
        if revert_bits & mask::ON_TOP != 0 {
            active_settings.always_on_top_mode = active.previous_pin;
        }
        if revert_bits & mask::WIN_SIZE != 0 {
            transition.window_size = transition
                .window_size
                .or_else(|| self.baseline.window_width.zip(self.baseline.window_height));
        } else {
            transition.window_size = None;
        }
        if revert_bits & mask::SPEED == 0 {
            transition.speed = None;
        }
        for (pid, forced_disabled) in active.plugin_overrides {
            if active_settings.disabled_plugins.contains(&pid) == forced_disabled {
                let base_disabled = self.baseline.disabled_plugins.contains(&pid);
                set_plugin_disabled(&mut active_settings.disabled_plugins, &pid, base_disabled);
                if record_plugin_deltas {
                    if base_disabled {
                        transition.disable_plugins.push(pid);
                    } else {
                        transition.enable_plugins.push(pid);
                    }
                }
            }
        }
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
        // Actual bounds arrive at preset switch and shutdown. A resize after a
        // peer's revert releases the local size before choosing the next layout.
        if let Some((width, height)) = current_layout.window_size
            && self.retired_window_size.is_some()
            && self.can_remember_window_size((width, height))
        {
            self.retired_window_size = None;
            active_settings.window_width = Some(width);
            active_settings.window_height = Some(height);
        }
        // Keep an unknown original size unknown across a chain of presets.
        let window_size = self
            .active
            .as_ref()
            .filter(|a| a.active_mask & mask::WIN_SIZE != 0)
            .map_or(current_layout.window_size, |a| a.rollback.window_size);

        // 1. Revert active fields owned by the outgoing preset.
        let mut transition = self.revert_active_preset(active_settings, true);

        // 2. Apply incoming preset if not `"default"`.
        if target_id == "default" || target.is_none() {
            self.select(active_settings, "default");
            self.plugin_capture_baseline = self.baseline.disabled_plugins.clone();
            self.persist_baseline();
            return transition;
        }

        let preset = target.expect("checked is_some above");
        // The outgoing rollback is also the starting point for the incoming
        // preset. Unowned dimensions come directly from the current window.
        let previous_layout = PresetLayout {
            sidebar_mode: transition
                .sidebar_mode
                .unwrap_or(current_layout.sidebar_mode),
            aspect: transition.aspect.unwrap_or(current_layout.aspect),
            speed: transition.speed.unwrap_or(current_layout.speed),
            window_size,
            active_source: if transition.restore_local_source {
                None
            } else {
                transition
                    .open_source
                    .clone()
                    .or(current_layout.active_source)
            },
        };
        let incoming = self.apply_preset(target_id, preset, active_settings, previous_layout);
        transition.sidebar_mode = incoming.sidebar_mode.or(transition.sidebar_mode);
        transition.window_size = incoming.window_size.or(transition.window_size);
        transition.speed = incoming.speed.or(transition.speed);
        transition.aspect = incoming.aspect.or(transition.aspect);
        if incoming.open_source.is_some() {
            transition.open_source = incoming.open_source;
            transition.restore_local_source = false;
        }
        for id in incoming.enable_plugins {
            transition.disable_plugins.retain(|x| x != &id);
            if !transition.enable_plugins.contains(&id) {
                transition.enable_plugins.push(id);
            }
        }
        for id in incoming.disable_plugins {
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
        let Some(active) = &mut self.active else {
            return;
        };
        if active_settings.active_preset != updated.id {
            return;
        }
        let mut probe = (*self.baseline).clone();
        let mut eval = evaluate_preset(updated, &mut probe);
        if active.active_mask & mask::DIR_OPEN == 0 {
            active.previous_directory_open = active_settings.directory_open;
        }
        if active.active_mask & mask::ON_TOP == 0 {
            active.previous_pin = active_settings.always_on_top_mode;
        }
        // Capturing a size doesn't resize this window or take ownership of its bounds.
        if active.active_mask & mask::WIN_SIZE == 0 {
            eval.bits &= !mask::WIN_SIZE;
        }
        active.initial_mask = eval.bits;
        active.active_mask = eval.bits;
        active.applied = active_settings.clone();
        active.rollback.retain_layout_changes(&eval.changes);
        active.plugin_overrides = eval.plugin_overrides.clone();
        active.initial_plugins = eval.plugin_overrides;
    }

    /// Apply the same explicit assignments to this window and to the clean baseline.
    /// Compute toggles, relative adjustments and live playback values before calling.
    /// A preset field is released only when this edit changes its effective value.
    /// Returns whether the window changed, independently of the disk write result.
    pub fn record_user_edit(
        &mut self,
        settings: &mut Settings,
        mode: PersistMode,
        assign: impl Fn(&mut Settings),
    ) -> bool {
        let mut edited = settings.clone();
        assign(&mut edited);
        if edited == *settings {
            return false;
        }

        let mut next = self.baseline().clone();
        assign(&mut next);
        if let Some(active) = &mut self.active {
            // A deliberate speed edit also releases the live player. A later
            // save in either window must not resurrect the old playback speed.
            if edited.speed != settings.speed {
                active.rollback.speed = None;
            }
            for &bit in ALL_BITS {
                if active.active_mask & bit != 0
                    && !field_matches(bit, settings, &edited)
                    && !field_matches(bit, &edited, &active.applied)
                {
                    active.active_mask &= !bit;
                }
            }
            // A grouped action can leave one preset-controlled value untouched.
            copy_masked_fields(active.active_mask, &mut next, &self.baseline);
        }
        *settings = edited;
        if next != *self.baseline {
            self.baseline = Arc::new(next);
            self.deferred_save_dirty = !self.is_settings_write_blocked();
        }
        if mode == PersistMode::Immediate {
            self.flush_deferred_save();
        }
        true
    }

    /// A plugin toggle owns only its own ID, even while a preset forces other IDs.
    pub fn set_plugin_disabled(&mut self, settings: &mut Settings, id: &str, disabled: bool) {
        set_plugin_disabled(&mut settings.disabled_plugins, id, disabled);
        if let Some(active) = &mut self.active {
            active.plugin_overrides.remove(id);
        }
        if self.baseline.disabled_plugins.iter().any(|p| p == id) != disabled {
            set_plugin_disabled(
                &mut Arc::make_mut(&mut self.baseline).disabled_plugins,
                id,
                disabled,
            );
            self.deferred_save_dirty = !self.is_settings_write_blocked();
        }
        self.flush_deferred_save();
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
        disabled_plugins: &[String],
        apply_appearance_defaults: impl Fn(&mut Settings),
    ) -> PresetTransition {
        let transition = self.revert_untouched_for_appearance_reset(active_settings);
        for settings in [active_settings, Arc::make_mut(&mut self.baseline)] {
            apply_appearance_defaults(settings);
            settings.active_preset = "default".into();
            for id in disabled_plugins {
                set_plugin_disabled(&mut settings.disabled_plugins, id, true);
            }
        }
        self.plugin_capture_baseline = self.baseline.disabled_plugins.clone();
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
            if let Some(active_preset) = &self.active {
                for (id, &forced_disabled) in &active_preset.initial_plugins {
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
        self.active.as_ref().is_some_and(|active| {
            active.active_mask != active.initial_mask
                || ALL_BITS.iter().any(|&bit| {
                    active.initial_mask & bit != 0
                        && !field_matches(bit, active_settings, &active.applied)
                })
                || active
                    .initial_plugins
                    .iter()
                    .any(|(id, &dis)| active_settings.disabled_plugins.contains(id) != dis)
        })
    }

    fn persist_baseline(&mut self) {
        if self.is_settings_write_blocked() {
            self.deferred_save_dirty = false;
            return;
        }
        let Some(ref path) = self.settings_path else {
            self.deferred_save_dirty = false;
            return;
        };
        match self.baseline.write_to(path, Some(&self.saved_baseline)) {
            Ok(()) => {
                self.saved_baseline = self.baseline.clone();
                self.save_pending = false;
                self.deferred_save_dirty = false;
            }
            Err(e) => {
                log::error!("could not save settings.conf: {e}");
                self.deferred_save_dirty = false;
                match e.kind() {
                    std::io::ErrorKind::InvalidData => {
                        self.write_guard.mark_load_error();
                        self.save_pending = false;
                    }
                    std::io::ErrorKind::WouldBlock
                        if crate::profile_restore::is_restore_pending(path) =>
                    {
                        self.write_guard.mark_restore_conflict();
                        self.save_pending = false;
                    }
                    _ => self.save_pending = true,
                }
            }
        }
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
