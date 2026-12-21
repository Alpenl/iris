//! Unified built-in, plugin-contributed, and custom workspace preset orchestration
//! on [`super::AppModel`].

use std::collections::BTreeSet;
use std::time::Instant;

use iris_core::ownership::ControlledStateKey;
use iris_core::player::Command;
use iris_core::preset::{
    PresetCaptureScope, PresetLayout, WorkspacePreset, is_plugin_preset_id, parse_plugin_preset_id,
    plugin_preset_id,
};
use iris_plugin_host::PluginStatus;

use super::AppModel;
use crate::playback::SessionPort;
use crate::plugins::{ActiveSource, PluginBatchOutcome, WorkbenchExitReason};
use crate::workbench::{PresetSwitchStep, WorkbenchDomainChanges};

/// Outcome of a stream-guarded workspace preset switch.
#[derive(Debug)]
pub enum GuardedPresetSwitchOutcome {
    /// Requested preset ID does not exist (or is unavailable in Safe Mode).
    NotFound,
    /// Applying this preset would disable plugin(s) actively streaming in this or another window;
    /// zero state has been mutated so the caller may prompt the user and cancel or retry with `confirmed = true`.
    NeedsConfirmation {
        preset_id: String,
        affected_plugins: Vec<String>,
    },
    /// Preset switch completed cleanly.
    Switched(Box<PresetSwitchOutcome>),
}

/// Complete outcome of switching to (or reapplying / falling back) a workspace preset.
#[derive(Debug)]
pub struct PresetSwitchOutcome {
    pub active_preset_id: String,
    pub active_preset_name: String,
    pub cleared_sidebar_plugins: Vec<String>,
    pub command_errors: Vec<anyhow::Error>,
    pub plugin_outcome: PluginBatchOutcome,
    pub workbench: WorkbenchDomainChanges,
}

/// Combined outcome of saving current state as a new custom preset and activating it.
#[derive(Debug)]
pub struct PresetSaveOutcome {
    pub saved_id: String,
    pub saved_name: String,
    pub switched: PresetSwitchOutcome,
}

/// Combined outcome of deleting a custom preset (including fallback switch when active).
#[derive(Debug)]
pub struct PresetDeleteOutcome {
    pub deleted_id: String,
    pub workbench: WorkbenchDomainChanges,
    pub fallback_switch: Option<PresetSwitchOutcome>,
}

impl<S> AppModel<S> {
    /// Returns the unified ordered list of all available presets:
    /// Built-in → enabled Plugin presets (skipped in Safe Mode) → user Custom presets.
    pub fn all_presets(&self) -> Vec<WorkspacePreset> {
        let mut out: Vec<WorkspacePreset> = self
            .workbench
            .presets()
            .list()
            .iter()
            .filter(|p| p.is_builtin())
            .cloned()
            .collect();
        if !self.is_safe_mode() {
            out.extend(self.plugins.plugin_presets());
        }
        out.extend(self.workbench.presets().custom_presets());
        out
    }

    /// Resolves any preset by canonical ID (built-in, custom slug, or `"plugin:<pid>"`).
    pub fn find_preset(&self, id: &str) -> Option<WorkspacePreset> {
        if is_plugin_preset_id(id) {
            if self.is_safe_mode() {
                None
            } else {
                self.plugins.find_plugin_preset(id)
            }
        } else {
            self.workbench.presets().get(id).cloned()
        }
    }

    /// Returns the next preset ID in cycle order across Built-in → Plugin → Custom presets.
    pub fn next_preset_id(&self) -> String {
        let mut ids: Vec<String> = self
            .workbench
            .presets()
            .list()
            .iter()
            .filter(|p| p.is_builtin())
            .map(|p| p.id.clone())
            .collect();
        if !self.is_safe_mode() {
            ids.extend(self.plugins.plugin_preset_ids());
        }
        ids.extend(
            self.workbench
                .presets()
                .list()
                .iter()
                .filter(|p| p.is_custom())
                .map(|p| p.id.clone()),
        );
        if ids.is_empty() {
            return "default".into();
        }
        let cur = self.workbench.settings.active_preset.as_str();
        let next_ix = ids
            .iter()
            .position(|id| id == cur)
            .map_or(0, |ix| (ix + 1) % ids.len());
        ids.swap_remove(next_ix)
    }

    /// Returns whether the active non-default preset has been manually tweaked since activation.
    pub fn is_preset_modified(&self) -> bool {
        self.workbench.is_preset_modified()
    }

    /// Returns the active preset's canonical display name if present in the catalog.
    pub fn active_preset_display_name(&self) -> Option<String> {
        let id = self.workbench.settings.active_preset.as_str();
        if is_plugin_preset_id(id) {
            self.plugins.find_plugin_preset_name(id)
        } else {
            self.workbench
                .presets()
                .get(id)
                .map(|p| p.localized_name(self.active_locale).to_owned())
        }
    }

    /// Updates a custom preset's display name and description.
    pub fn rename_custom_preset(
        &mut self,
        id: &str,
        name: &str,
        description: &str,
    ) -> Result<bool, String> {
        self.workbench.rename_custom_preset(id, name, description)
    }
}

impl<S: SessionPort> AppModel<S> {
    pub(super) fn capture_current_layout_snap(
        &self,
        window_size: Option<(f32, f32)>,
    ) -> PresetLayout {
        let st = self.playback.session().state();
        let active_source = match self.catalog.active_source() {
            ActiveSource::Plugin(ps) => Some((ps.plugin_id.clone(), ps.source_id.clone())),
            ActiveSource::Local => None,
        };
        PresetLayout {
            sidebar_mode: self.catalog.sidebar_mode(),
            window_size,
            speed: st.speed,
            aspect: st.aspect,
            active_source,
        }
    }

    pub(super) fn finish_preset_switch_step(
        &mut self,
        target_id: &str,
        target_name: String,
        mut step: PresetSwitchStep,
        send_exit_event: bool,
        now: Instant,
    ) -> PresetSwitchOutcome {
        let mut plugin_outcome = PluginBatchOutcome::default();
        let mut cleared_sidebar_plugins = Vec::new();
        let mut command_errors = Vec::new();

        // 1. Notify outgoing plugin preset of deactivation (strictly scoped to owner).
        if send_exit_event
            && step.prev_preset_id != target_id
            && let Some(old_pid) = parse_plugin_preset_id(&step.prev_preset_id)
        {
            let old_pid = old_pid.to_owned();
            let out =
                self.with_plugin_ctx(|ctrl, ctx| ctrl.send_preset_deactivated(ctx, &old_pid, now));
            plugin_outcome.merge(out);
        }

        // 2. Reconcile plugin enablement delta (only built-in / custom presets emit these).
        let active_disabled = self.workbench.settings.disabled_plugins.clone();
        let mut toggled_any = false;
        let plugin_toggles: Vec<(String, bool)> = self
            .plugins
            .list()
            .iter()
            .filter_map(|p| {
                let want_enabled = !active_disabled.iter().any(|d| d == &p.id);
                (p.enabled != want_enabled).then(|| (p.id.clone(), want_enabled))
            })
            .collect();
        for (pid, want_enabled) in &plugin_toggles {
            toggled_any = true;
            if !*want_enabled {
                cleared_sidebar_plugins.push(pid.clone());
                self.playback.release_automation_owner(pid);
                if self
                    .custom_workbench
                    .as_ref()
                    .is_some_and(|wb| wb.plugin_id == *pid)
                {
                    let _ = self.exit_custom_workbench(WorkbenchExitReason::PluginDisabled);
                }
            }
            let out = self.with_plugin_ctx(|ctrl, ctx| {
                ctrl.toggle_plugin_enabled(ctx, pid, *want_enabled, now)
            });
            plugin_outcome.merge(out);
        }
        if toggled_any {
            step.changes.theme_changed = true;
            step.changes.layout_changed = true;
        }

        // 3. Reconcile active visual theme against plugin UiTheme grant without corrupting baseline.
        let theme_id = self.workbench.settings.theme_id.clone();
        if self.plugins.select_theme(&theme_id).is_err() {
            let baseline_theme = self.workbench.baseline_settings().theme_id.clone();
            let fallback = if baseline_theme != theme_id
                && self.plugins.select_theme(&baseline_theme).is_ok()
            {
                baseline_theme
            } else {
                let _ = self.plugins.select_theme("graphite");
                "graphite".to_owned()
            };
            log::warn!(
                "preset theme `{theme_id}` rejected or unavailable; falling back to `{fallback}`"
            );
            self.workbench.fallback_rejected_preset_theme(&fallback);
            step.changes.theme_changed = true;
        }

        // 4. Push updated playback settings, speed, and aspect onto the live playback session.
        let active_settings = self.workbench.settings.clone();
        if !active_settings.on_eof.is_loop_file() {
            self.last_non_loop_on_eof = active_settings.on_eof;
        }
        self.playback.session_mut().apply_settings(&active_settings);
        if let Some(speed) = step.transition.speed {
            if let Err(err) = self
                .playback
                .session_mut()
                .execute(Command::SetSpeed(speed))
            {
                command_errors.push(err);
            } else {
                self.playback
                    .ownership_mut()
                    .record_preset_change(ControlledStateKey::PlaybackSpeed);
            }
        }
        if let Some(aspect) = step.transition.aspect {
            if let Err(err) = self
                .playback
                .session_mut()
                .execute(Command::SetAspect(aspect))
            {
                command_errors.push(err);
            } else {
                self.playback
                    .ownership_mut()
                    .record_preset_change(ControlledStateKey::AspectRatio);
            }
        }

        // 5. Apply optional plugin source navigation BEFORE sidebar_mode so `browse_plugin_source`
        //    (which resets `sidebar_mode = SidebarMode::Browse`) never clobbers an explicit preset tab.
        if let Some((src_pid, src_id)) = step.transition.open_source {
            let source_ready = self
                .plugins
                .media_sources()
                .iter()
                .any(|(pid, _, s)| *pid == src_pid && s.id == src_id);
            let just_enabled = plugin_toggles
                .iter()
                .any(|(pid, want)| *want && pid == &src_pid);
            let wanted_enabled = !active_disabled.iter().any(|d| d == &src_pid);
            let still_loading = !source_ready
                && (just_enabled || self.is_plugin_source_still_loading(&src_pid, wanted_enabled));
            if still_loading {
                // Plugin was just enabled (or is still initializing / dormant); wake dormant plugins
                // and defer navigation until ready so `reconcile_plugin_presets` opens it cleanly.
                if self.is_plugin_dormant(&src_pid) {
                    let _ = self.plugins.activate_plugin(&src_pid);
                }
                self.workbench.pending_startup_open_source = Some((src_pid, src_id));
            } else {
                let (_, browse_out) =
                    self.browse_plugin_source(&src_pid, &src_id, None, None, None, now);
                plugin_outcome.merge(browse_out);
            }
        } else if step.transition.restore_local_source && !self.catalog.active_source().is_local() {
            plugin_outcome.merge(self.browse_local_source());
        }
        if let Some(mode) = step.transition.sidebar_mode {
            self.set_sidebar_mode(mode);
        }

        // 6. Notify incoming plugin preset of activation (deferred automatically until Ready).
        if let Some(new_pid) = parse_plugin_preset_id(target_id) {
            let new_pid = new_pid.to_owned();
            let out =
                self.with_plugin_ctx(|ctrl, ctx| ctrl.send_preset_activated(ctx, &new_pid, now));
            plugin_outcome.merge(out);
        }

        self.reconcile_plugin_outcome(&mut plugin_outcome);
        if plugin_outcome.dirty_slots.theme || plugin_outcome.domain.theme_changed {
            step.changes.theme_changed = true;
            step.changes.layout_changed = true;
        }
        let ws_out = self.broadcast_plugin_workspace_changed(now);
        plugin_outcome.merge(ws_out);
        let state_out = self.broadcast_plugin_state_changed(now);
        plugin_outcome.merge(state_out);

        PresetSwitchOutcome {
            active_preset_id: self.workbench.settings.active_preset.clone(),
            active_preset_name: target_name,
            cleared_sidebar_plugins,
            command_errors,
            plugin_outcome,
            workbench: step.changes,
        }
    }

    fn switch_to_resolved_preset_inner(
        &mut self,
        id: &str,
        target: Option<&WorkspacePreset>,
        window_size: Option<(f32, f32)>,
        now: Instant,
    ) -> PresetSwitchOutcome {
        let target_name = target.map_or_else(
            || {
                self.active_locale
                    .pick("默认工作区", "Default Workspace")
                    .to_owned()
            },
            |p| p.localized_name(self.active_locale).to_owned(),
        );
        let current_layout = self.capture_current_layout_snap(window_size);
        let step = self
            .workbench
            .switch_to_resolved_preset(id, target, current_layout);
        self.finish_preset_switch_step(id, target_name, step, true, now)
    }

    /// Dry-runs switching to `preset_id` against a write-blocked clone of `PresetRuntime`
    /// (ZERO mutation and ZERO disk I/O) and returns the sorted list of actively streaming
    /// plugin IDs (across this window and `peer_active_streams`) that would be disabled.
    pub fn affected_streaming_plugins_for_preset(
        &self,
        preset_id: &str,
        peer_active_streams: &BTreeSet<String>,
    ) -> Vec<String> {
        let mut active_streams = self.active_playing_plugin_ids();
        active_streams.extend(peer_active_streams.iter().cloned());
        if active_streams.is_empty() {
            return Vec::new();
        }
        let target = if preset_id == "default" {
            None
        } else {
            let Some(preset) = self.find_preset(preset_id) else {
                return Vec::new();
            };
            Some(preset)
        };
        let mut probe_rt = self.workbench.preset_rt.clone();
        probe_rt.block_settings_writes();
        let mut probe_settings = self.workbench.settings.clone();
        let layout = self.capture_current_layout_snap(None);
        let _ = probe_rt.switch_to_preset(preset_id, target.as_ref(), &mut probe_settings, layout);
        active_streams
            .into_iter()
            .filter(|pid| probe_settings.disabled_plugins.iter().any(|d| d == pid))
            .collect()
    }

    /// Switches to `id` with an active-stream confirmation guard: if `confirmed == false`
    /// and switching would disable any plugin currently streaming in this or a peer window,
    /// returns [`GuardedPresetSwitchOutcome::NeedsConfirmation`] with ZERO state mutation.
    pub fn try_switch_preset_guarded(
        &mut self,
        id: &str,
        window_size: Option<(f32, f32)>,
        peer_active_streams: &BTreeSet<String>,
        confirmed: bool,
        now: Instant,
    ) -> GuardedPresetSwitchOutcome {
        let target = if id == "default" {
            None
        } else {
            let Some(preset) = self.find_preset(id) else {
                return GuardedPresetSwitchOutcome::NotFound;
            };
            Some(preset)
        };
        if !confirmed {
            let affected = self.affected_streaming_plugins_for_preset(id, peer_active_streams);
            if !affected.is_empty() {
                return GuardedPresetSwitchOutcome::NeedsConfirmation {
                    preset_id: id.to_owned(),
                    affected_plugins: affected,
                };
            }
        }
        GuardedPresetSwitchOutcome::Switched(Box::new(self.switch_to_resolved_preset_inner(
            id,
            target.as_ref(),
            window_size,
            now,
        )))
    }

    /// Switches to any built-in, plugin, or custom workspace preset by canonical ID.
    pub fn switch_preset(
        &mut self,
        id: &str,
        window_size: Option<(f32, f32)>,
        now: Instant,
    ) -> Option<PresetSwitchOutcome> {
        let target = if id == "default" {
            None
        } else {
            Some(self.find_preset(id)?)
        };
        Some(self.switch_to_resolved_preset_inner(id, target.as_ref(), window_size, now))
    }

    /// Reapplies the currently active preset cleanly (discarding transient tweaks while
    /// keeping the clean personal baseline intact).
    pub fn reapply_active_preset(
        &mut self,
        window_size: Option<(f32, f32)>,
        now: Instant,
    ) -> Option<PresetSwitchOutcome> {
        let id = self.workbench.settings.active_preset.clone();
        self.switch_preset(&id, window_size, now)
    }

    /// Captures live workspace state into a new custom preset, saves `presets.json`,
    /// and switches onto the newly saved preset.
    pub fn save_current_as_preset(
        &mut self,
        name: String,
        description: String,
        scope: PresetCaptureScope,
        default_name: &str,
        window_size: Option<(f32, f32)>,
        now: Instant,
    ) -> Result<PresetSaveOutcome, String> {
        let layout_snap = self.capture_current_layout_snap(window_size);
        let saved = self.workbench.capture_and_save_custom_preset(
            name,
            description,
            scope,
            default_name,
            &layout_snap,
        )?;
        let switched = self
            .switch_preset(&saved.saved_id, window_size, now)
            .ok_or_else(|| "saved preset could not be activated".to_owned())?;
        Ok(PresetSaveOutcome {
            saved_id: saved.saved_id,
            saved_name: saved.saved_name,
            switched,
        })
    }

    /// Updates an existing custom preset's sparse patches from current live state.
    pub fn update_preset_from_current(
        &mut self,
        id: &str,
        scope: PresetCaptureScope,
        window_size: Option<(f32, f32)>,
    ) -> Result<Option<WorkbenchDomainChanges>, String> {
        let layout_snap = self.capture_current_layout_snap(window_size);
        self.workbench.update_custom_preset(id, scope, &layout_snap)
    }

    /// Clones any built-in, plugin, or custom preset into a new editable custom preset
    /// and switches to it.
    pub fn duplicate_preset_as_custom(
        &mut self,
        source_id: &str,
        new_name: &str,
        window_size: Option<(f32, f32)>,
        now: Instant,
    ) -> Result<PresetSaveOutcome, String> {
        let source = self
            .find_preset(source_id)
            .ok_or_else(|| format!("preset `{source_id}` not found"))?;
        let saved =
            self.workbench
                .duplicate_preset_as_custom(&source, new_name, self.active_locale)?;
        let switched = self
            .switch_preset(&saved.saved_id, window_size, now)
            .ok_or_else(|| "duplicated preset could not be activated".to_owned())?;
        Ok(PresetSaveOutcome {
            saved_id: saved.saved_id,
            saved_name: saved.saved_name,
            switched,
        })
    }

    /// Deletes a custom preset; falls back cleanly to `"default"` if it was currently active.
    pub fn delete_custom_preset(
        &mut self,
        id: &str,
        window_size: Option<(f32, f32)>,
        now: Instant,
    ) -> Result<Option<PresetDeleteOutcome>, String> {
        let Some(step) = self.workbench.delete_custom_preset(id)? else {
            return Ok(None);
        };
        let fallback_switch = if step.was_active {
            self.switch_preset("default", window_size, now)
        } else {
            None
        };
        Ok(Some(PresetDeleteOutcome {
            deleted_id: step.deleted_id,
            workbench: step.changes,
            fallback_switch,
        }))
    }

    /// Handles a user-initiated `HostCommand::ActivatePreset` request strictly scoped to
    /// `plugin_id`'s own preset (or exiting `plugin_id`'s own active preset when `active == false`).
    ///
    /// Enforces capability parity (`ControlPlayback` / `UiTheme` / `UiSidebar` / `MediaSource`)
    /// so zero-permission plugins cannot smuggle playback or window overrides via
    /// `SetPreset` + `ActivatePreset`.
    pub fn apply_plugin_preset_request(
        &mut self,
        plugin_id: &str,
        active: bool,
        window_size: Option<(f32, f32)>,
        now: Instant,
    ) -> Option<PresetSwitchOutcome> {
        if active {
            let full_id = plugin_preset_id(plugin_id);
            let preset = self.find_preset(&full_id)?;
            if !self
                .plugins
                .is_plugin_preset_authorized_for_programmatic_activation(plugin_id, &preset)
            {
                log::warn!(
                    "rejecting programmatic ActivatePreset `{full_id}` from `{plugin_id}`: missing required capability"
                );
                return None;
            }
            Some(self.switch_to_resolved_preset_inner(&full_id, Some(&preset), window_size, now))
        } else {
            let is_owned_active =
                parse_plugin_preset_id(&self.workbench.settings.active_preset) == Some(plugin_id);
            if is_owned_active {
                self.switch_preset("default", window_size, now)
            } else {
                None
            }
        }
    }

    fn is_plugin_dormant(&self, plugin_id: &str) -> bool {
        self.plugins
            .list()
            .iter()
            .any(|p| p.id == plugin_id && p.enabled && p.status == PluginStatus::Dormant)
    }

    fn is_plugin_source_still_loading(&self, src_pid: &str, wanted_enabled: bool) -> bool {
        self.plugins.list().iter().any(|p| {
            p.id == src_pid
                && (((p.enabled || wanted_enabled)
                    && matches!(
                        p.status,
                        PluginStatus::Dormant | PluginStatus::Loading | PluginStatus::Stopping
                    ))
                    || (wanted_enabled && p.status == PluginStatus::Disabled)
                    || ((p.enabled || wanted_enabled)
                        && p.status == PluginStatus::Ready
                        && !self.plugins.is_synced(src_pid)))
        })
    }

    /// Reconciles deferred startup plugin presets, deferred startup `open_source` navigation,
    /// and cleans up orphaned active plugin presets when a plugin disables, uninstalls, fails,
    /// or removes a preset via `SetPresets`.
    pub fn reconcile_plugin_presets(
        &mut self,
        window_size: Option<(f32, f32)>,
        now: Instant,
    ) -> Option<PresetSwitchOutcome> {
        // Native-only overflow windows (5th+ concurrent window beyond `MAX_PLUGIN_WINDOWS`)
        // have no connected plugin session and must never downgrade active plugin presets
        // or clear deferred plugin navigation on behalf of sibling windows.
        if self.is_safe_mode() || !self.plugins.window().is_connected() {
            return None;
        }
        // A local disable changes preferences before the host publishes its
        // new catalog. A pending uninstall revokes the same binding but leaves
        // the preference intact until the host confirms removal.
        let wanted_enabled = |id: &str| {
            !self
                .workbench
                .settings
                .disabled_plugins
                .iter()
                .any(|d| d == id)
        };
        // 0. Deferred `open_source` from a cold-startup custom preset awaiting plugin discovery.
        if let Some((src_pid, src_id)) = self.workbench.pending_startup_open_source.clone() {
            let source_ready = self
                .plugins
                .media_sources()
                .iter()
                .any(|(pid, _, s)| *pid == src_pid && s.id == src_id);
            let still_loading = !source_ready
                && self.is_plugin_source_still_loading(&src_pid, wanted_enabled(&src_pid));
            if source_ready {
                self.workbench.pending_startup_open_source = None;
                let prev_mode = self.catalog.sidebar_mode();
                let (_, browse_out) =
                    self.browse_plugin_source(&src_pid, &src_id, None, None, None, now);
                self.set_sidebar_mode(prev_mode);
                let active_id = self.workbench.settings.active_preset.clone();
                let active_name = self
                    .find_preset(&active_id)
                    .map(|p| p.localized_name(self.active_locale).to_owned())
                    .unwrap_or_else(|| active_id.clone());
                return Some(PresetSwitchOutcome {
                    active_preset_id: active_id,
                    active_preset_name: active_name,
                    cleared_sidebar_plugins: Vec::new(),
                    command_errors: Vec::new(),
                    plugin_outcome: browse_out,
                    workbench: WorkbenchDomainChanges::changed(),
                });
            } else if still_loading {
                if self.is_plugin_dormant(&src_pid) {
                    let _ = self.plugins.activate_plugin(&src_pid);
                }
            } else {
                self.workbench.pending_startup_open_source = None;
            }
        }
        // 1. Deferred startup plugin preset awaiting plugin catalog/ready state.
        if let Some(wanted) = self.workbench.pending_startup_preset.clone() {
            if let Some(owner_pid) = parse_plugin_preset_id(&wanted)
                && wanted_enabled(owner_pid)
            {
                if let Some(preset) = self.find_preset(&wanted) {
                    let initial_layout = self.capture_current_layout_snap(window_size);
                    let step = self
                        .workbench
                        .apply_resolved_startup_preset(&preset, initial_layout);
                    return Some(self.finish_preset_switch_step(
                        &wanted,
                        preset.localized_name(self.active_locale).to_owned(),
                        step,
                        false,
                        now,
                    ));
                }
                if self.plugins.is_plugin_attaching_or_loading(owner_pid) {
                    if self.is_plugin_dormant(owner_pid) {
                        let _ = self.plugins.activate_plugin(owner_pid);
                    }
                    return None;
                }
            }
            self.workbench.pending_startup_preset = None;
            return self.switch_preset("default", window_size, now);
        }

        // 2. Live active plugin preset disappeared (plugin disabled/uninstalled/removed via SetPresets).
        let active_id = self.workbench.settings.active_preset.clone();
        if let Some(owner_pid) = parse_plugin_preset_id(&active_id) {
            if !wanted_enabled(owner_pid)
                || (self.find_preset(&active_id).is_none()
                    && !self.plugins.is_plugin_attaching_or_loading(owner_pid))
            {
                return self.switch_preset("default", window_size, now);
            }
            if self.find_preset(&active_id).is_none() && self.is_plugin_dormant(owner_pid) {
                let _ = self.plugins.activate_plugin(owner_pid);
            }
        }
        None
    }
}
