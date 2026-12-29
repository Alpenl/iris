//! Unified built-in, plugin-contributed, and custom workspace preset orchestration
//! on [`super::AppModel`].

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use iris_api::v2::{Capability, Id};
use iris_core::media_uri::MediaUri;
use iris_core::ownership::ControlledStateKey;
use iris_core::player::Command;
use iris_core::preset::{
    PresetCaptureScope, PresetLayout, PresetTransition, WorkspacePreset, is_plugin_preset_id,
    parse_plugin_preset_id, plugin_preset_id,
};
use iris_plugin_host::PluginStatus;

use super::AppModel;
use crate::playback::SessionPort;
use crate::plugins::{ActiveSource, PluginBatchOutcome};
use crate::workbench::{PresetSwitchStep, WorkbenchDomainChanges};

/// An explicit user operation. Programmatic plugin activation, startup,
/// profile restore and platform recovery cannot consume a user's confirmation.
#[derive(Clone, Debug)]
pub enum PresetSwitchRequest {
    Activate(String),
    Reapply,
    Save {
        name: String,
        description: String,
        scope: PresetCaptureScope,
    },
    Duplicate {
        source_id: String,
        name: String,
    },
    Delete(String),
}

/// The prompt exposes only the window and plugin, never a private media URI.
/// Only the exact Arc issued by this AppModel can settle the pending request.
#[derive(Debug)]
pub struct PresetSwitchPrompt {
    pub request: PresetSwitchRequest,
    pub target_name: String,
    pub streams: Vec<(u64, String)>,
    pub changed: bool,
}

impl PresetSwitchPrompt {
    pub fn affected(&self) -> &[(u64, String)] {
        &self.streams
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PresetInstallation {
    id: String,
    digest: [u8; 32],
    grants: [bool; 4],
}

/// Facts from one live playback window, scoped to an admission rather than
/// playback position, focus, dimensions or the current seek revision.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PresetStream {
    window: u64,
    plugin_id: String,
    installation: Option<PresetInstallation>,
    media: Id,
    load: u64,
    session: Option<Id>,
    item: Option<(String, String)>,
}

/// Emitted only after the approved switch actually disables the provider.
/// The receipt stays opaque outside the preset domain, including in logs.
pub struct PresetPeerStops(Vec<PresetStream>);

impl std::fmt::Debug for PresetPeerStops {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PresetPeerStops")
            .field("count", &self.0.len())
            .finish()
    }
}

pub(super) struct PendingPresetSwitch {
    prompt: Arc<PresetSwitchPrompt>,
    from: String,
    preview: PresetSwitchPreview,
}

struct PresetSwitchPreview {
    target: WorkspacePreset,
    installation: Option<PresetInstallation>,
    affected: BTreeSet<PresetStream>,
}

/// Outcome of a stream-guarded workspace preset operation.
#[derive(Debug)]
pub enum GuardedPresetSwitchOutcome {
    Unavailable,
    NeedsConfirmation(Arc<PresetSwitchPrompt>),
    Switched(Box<PresetSwitchOutcome>),
    Deleted(Box<PresetDeleteOutcome>),
}

/// Complete outcome of switching to (or reapplying / falling back) a workspace preset.
#[derive(Debug)]
pub struct PresetSwitchOutcome {
    pub active_preset_id: String,
    pub active_preset_name: String,
    pub cleared_sidebar_plugins: Vec<String>,
    pub peer_stops: Option<Arc<PresetPeerStops>>,
    pub command_errors: Vec<anyhow::Error>,
    pub plugin_outcome: PluginBatchOutcome,
    pub workbench: WorkbenchDomainChanges,
}

/// Combined outcome of deleting a custom preset (including fallback switch when active).
#[derive(Debug)]
pub struct PresetDeleteOutcome {
    pub deleted_id: String,
    pub deleted_name: String,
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
}

impl<S: SessionPort> AppModel<S> {
    pub(super) fn capture_current_layout_snap(
        &self,
        window_size: Option<(f32, f32)>,
    ) -> PresetLayout {
        let st = self.playback.session().state();
        let active_source = match self.catalog.active_source() {
            ActiveSource::Plugin(ps) => Some((ps.plugin_id.clone(), ps.source_id.clone())),
            ActiveSource::Local | ActiveSource::Archive => None,
        };
        PresetLayout {
            sidebar_mode: self.catalog.sidebar_mode(),
            window_size,
            speed: self.playback.effective_baseline_speed(),
            aspect: st.aspect,
            active_source,
        }
    }

    pub(super) fn apply_preset_playback(
        &mut self,
        transition: &PresetTransition,
    ) -> Vec<anyhow::Error> {
        let mut command_errors = Vec::new();
        let session_settings = self.session_settings();
        self.sync_last_non_loop_on_eof();
        self.playback
            .session_mut()
            .apply_settings(&session_settings);
        if let Some(speed) = transition.speed {
            if let Err(err) = self
                .playback
                .session_mut()
                .execute(Command::SetSpeed(speed))
            {
                command_errors.push(err);
            } else {
                self.playback
                    .record_preset_ownership(ControlledStateKey::PlaybackSpeed);
            }
        }
        if let Some(aspect) = transition.aspect {
            if let Err(err) = self
                .playback
                .session_mut()
                .execute(Command::SetAspect(aspect))
            {
                command_errors.push(err);
            } else {
                self.playback
                    .record_preset_ownership(ControlledStateKey::AspectRatio);
            }
        }

        command_errors
    }

    pub(super) fn finish_preset_switch_step(
        &mut self,
        target_id: &str,
        target_name: String,
        mut step: PresetSwitchStep,
        send_exit_event: bool,
        now: Instant,
    ) -> PresetSwitchOutcome {
        self.pending_preset_switch = None;
        let mut plugin_outcome = PluginBatchOutcome::default();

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
        let (plugin_toggles, cleared_sidebar_plugins, toggle_out) =
            self.reconcile_plugin_enablement_delta(now);
        plugin_outcome.merge(toggle_out);
        if !plugin_toggles.is_empty() {
            step.changes.theme_changed = true;
            step.changes.layout_changed = true;
        }

        // 3. Reconcile active visual theme against plugin UiTheme grant without corrupting baseline.
        if self.reconcile_selected_theme(true).1 {
            step.changes.theme_changed = true;
        }

        // 4. Push updated playback settings, speed, and aspect onto the live playback session.
        let command_errors = self.apply_preset_playback(&step.transition);

        // 5. Apply optional plugin source navigation BEFORE sidebar_mode so `browse_plugin_source`
        //    (which resets `sidebar_mode = SidebarMode::Browse`) never clobbers an explicit preset tab.
        if let Some((src_pid, src_id)) = step.transition.open_source {
            let source_ready = self
                .plugins
                .window()
                .media_sources()
                .iter()
                .any(|(pid, _, s)| *pid == src_pid && s.id == src_id);
            let just_enabled = plugin_toggles
                .iter()
                .any(|(pid, want)| *want && pid == &src_pid);
            let wanted_enabled = self.wants_plugin_enabled(&src_pid);
            let still_loading = !source_ready
                && (just_enabled || self.is_plugin_source_still_loading(&src_pid, wanted_enabled));
            if still_loading {
                // Plugin was just enabled (or is still initializing / dormant); wake dormant plugins
                // and defer navigation until ready so `reconcile_plugin_presets` opens it cleanly.
                if self.is_plugin_dormant(&src_pid) {
                    let _ = self.activate_window_plugin(&src_pid);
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
            self.catalog.set_sidebar_mode(mode);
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
            peer_stops: None,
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

    fn preset_installation(&self, plugin_id: &str) -> Option<PresetInstallation> {
        let (id, digest) = self.plugins.plugin_identity(plugin_id)?;
        let info = self
            .plugins
            .list()
            .iter()
            .find(|info| info.id == plugin_id)?;
        // A package can keep its digest when the user changes a grant.
        let grants = [
            Capability::ControlPlayback,
            Capability::UiTheme,
            Capability::UiSidebar,
            Capability::MediaSource,
        ]
        .map(|grant| info.has_capability(grant));
        Some(PresetInstallation {
            id: id.to_owned(),
            digest,
            grants,
        })
    }

    pub fn active_preset_streams(&self) -> BTreeSet<PresetStream> {
        let window = self.plugins.window();
        let item = self.playback.session().current_media_uri();
        self.active_playing_plugin_ids()
            .into_iter()
            .map(|plugin_id| {
                let session = window.active_stream_id(Some(&plugin_id));
                // Retain the media identity even with an admission. The host
                // can revoke the admission before a paused peer processes
                // the disable, while mpv still holds this exact item.
                let item = match &item {
                    Some(MediaUri::Plugin {
                        plugin_id: owner,
                        source_id,
                        entry_id,
                    }) if owner == &plugin_id => Some((source_id.clone(), entry_id.clone())),
                    _ => None,
                };
                PresetStream {
                    window: window.window_id().0,
                    installation: self.preset_installation(&plugin_id),
                    media: window.generation().media,
                    load: self.playback.load_generation(),
                    session,
                    plugin_id,
                    item,
                }
            })
            .collect()
    }

    /// Finish a sibling's confirmed disable without sending another enablement
    /// command or writing preferences. A delayed event cannot stop a replacement
    /// item, a new load of the same item, or a reinstalled provider.
    pub fn apply_peer_preset_stops(
        &mut self,
        stops: &PresetPeerStops,
        now: Instant,
    ) -> Option<(String, PluginBatchOutcome)> {
        let window = self.plugins.window();
        let expected = stops.0.iter().find(|s| s.window == window.window_id().0)?;
        let pid = &expected.plugin_id;
        if !self.settings().disabled_plugins.contains(pid)
            || expected.media != window.generation().media
            || expected.load != self.playback.load_generation()
        {
            return None;
        }
        // Revocation removes the live binding and session. The installed
        // package and the player's media identity still belong to this load.
        let installed = self
            .plugins
            .list()
            .iter()
            .find(|p| p.id == *pid)?
            .installed
            .as_ref()?;
        let owner = expected.installation.as_ref()?;
        if installed.installation_id != owner.id || installed.digest != owner.digest {
            return None;
        }
        let current = self
            .active_preset_streams()
            .into_iter()
            .find(|s| s.plugin_id == *pid)?;
        if current.item != expected.item
            || (current.session.is_some() && current.session != expected.session)
        {
            return None;
        }
        let mut out = self
            .with_plugin_ctx(|ctrl, mut ctx| ctrl.cleanup_playback(&mut ctx, Some(pid), None, now));
        self.reconcile_plugin_outcome(&mut out);
        Some((pid.clone(), out))
    }

    /// Use the same transition as the commit. Reverting an outgoing preset
    /// can disable a temporarily enabled plugin even for the default target.
    fn affected_preset_streams(
        &self,
        target: &WorkspacePreset,
        peer_streams: &BTreeSet<PresetStream>,
    ) -> BTreeSet<PresetStream> {
        let mut streams = self.active_preset_streams();
        streams.extend(peer_streams.iter().cloned());
        if streams.is_empty() {
            return streams;
        }
        let mut probe = self.workbench.preset_rt.clone();
        probe.block_settings_writes();
        let mut settings = self.workbench.settings.clone();
        probe.switch_to_preset(
            &target.id,
            Some(target),
            &mut settings,
            self.capture_current_layout_snap(None),
        );
        streams.retain(|stream| settings.disabled_plugins.contains(&stream.plugin_id));
        streams
    }

    /// All interactive entries, including a copy or deletion that activates a
    /// different preset, check the streams before any write to either file.
    pub fn try_switch_preset_guarded(
        &mut self,
        request: &PresetSwitchRequest,
        window_size: Option<(f32, f32)>,
        peer_streams: &BTreeSet<PresetStream>,
        now: Instant,
    ) -> Result<GuardedPresetSwitchOutcome, String> {
        self.pending_preset_switch = None;
        self.evaluate_preset_switch(request, None, window_size, peer_streams, now)
    }

    pub fn has_pending_preset_switch(&self) -> bool {
        self.pending_preset_switch.is_some()
    }

    pub fn cancel_preset_switch(&mut self, prompt: &Arc<PresetSwitchPrompt>) -> bool {
        self.pending_preset_switch
            .take_if(|pending| Arc::ptr_eq(&pending.prompt, prompt))
            .is_some()
    }

    /// Refresh only the displayed request. Even if the last stream ends, the
    /// user still decides whether to apply the preset or delete it.
    pub fn refresh_preset_switch(
        &mut self,
        prompt: &Arc<PresetSwitchPrompt>,
        window_size: Option<(f32, f32)>,
        peer_streams: &BTreeSet<PresetStream>,
    ) -> Option<Arc<PresetSwitchPrompt>> {
        let pending = self
            .pending_preset_switch
            .as_deref()
            .filter(|pending| Arc::ptr_eq(&pending.prompt, prompt))?;
        let Some(preview) =
            self.preview_preset_switch(&prompt.request, Some(pending), window_size, peer_streams)
        else {
            self.pending_preset_switch = None;
            return None;
        };
        // The same window and provider may already be playing a new load.
        let previous = &pending.preview.affected;
        let changed = if preview.affected == *previous {
            if preview.target.localized_name(self.active_locale) == prompt.target_name {
                return Some(Arc::clone(prompt));
            }
            prompt.changed
        } else {
            !preview.affected.is_subset(previous)
        };
        Some(self.present_preset_switch(&prompt.request, preview, changed))
    }

    pub fn confirm_preset_switch(
        &mut self,
        prompt: &Arc<PresetSwitchPrompt>,
        window_size: Option<(f32, f32)>,
        peer_streams: &BTreeSet<PresetStream>,
        now: Instant,
    ) -> Result<GuardedPresetSwitchOutcome, String> {
        let Some(approved) = self
            .pending_preset_switch
            .take_if(|pending| Arc::ptr_eq(&pending.prompt, prompt))
        else {
            return Ok(GuardedPresetSwitchOutcome::Unavailable);
        };
        self.evaluate_preset_switch(
            &prompt.request,
            Some(approved),
            window_size,
            peer_streams,
            now,
        )
    }

    fn preview_preset_switch(
        &self,
        request: &PresetSwitchRequest,
        pending: Option<&PendingPresetSwitch>,
        window_size: Option<(f32, f32)>,
        peer_streams: &BTreeSet<PresetStream>,
    ) -> Option<PresetSwitchPreview> {
        use PresetSwitchRequest as Request;

        let current = &self.workbench.settings.active_preset;
        let target = match request {
            Request::Activate(id) | Request::Duplicate { source_id: id, .. } => {
                self.find_preset(id)
            }
            Request::Reapply => self.find_preset(current),
            Request::Delete(id) => self.find_preset(id).filter(WorkspacePreset::is_custom),
            Request::Save {
                name,
                description,
                scope,
            } => Some(self.workbench.capture_custom_preset(
                name,
                description.clone(),
                *scope,
                &self.capture_current_layout_snap(window_size),
            )),
        }?;
        let installation = if let Some(pid) = parse_plugin_preset_id(&target.id) {
            Some(self.preset_installation(pid)?)
        } else {
            None
        };

        if pending.is_some_and(|p| {
            p.preview.target != target
                || p.preview.installation != installation
                || p.from != *current
        }) {
            return None;
        }

        let affected = match request {
            Request::Delete(id) if id != current => BTreeSet::new(),
            Request::Delete(_) => self.affected_preset_streams(
                self.workbench
                    .presets()
                    .get("default")
                    .expect("built-in default"),
                peer_streams,
            ),
            _ => self.affected_preset_streams(&target, peer_streams),
        };
        Some(PresetSwitchPreview {
            target,
            installation,
            affected,
        })
    }

    fn present_preset_switch(
        &mut self,
        request: &PresetSwitchRequest,
        preview: PresetSwitchPreview,
        changed: bool,
    ) -> Arc<PresetSwitchPrompt> {
        let prompt = Arc::new(PresetSwitchPrompt {
            request: request.clone(),
            changed,
            target_name: preview.target.localized_name(self.active_locale).to_owned(),
            streams: preview
                .affected
                .iter()
                .map(|s| (s.window, s.plugin_id.clone()))
                .collect(),
        });
        self.pending_preset_switch = Some(Box::new(PendingPresetSwitch {
            prompt: Arc::clone(&prompt),
            from: self.workbench.settings.active_preset.clone(),
            preview,
        }));
        prompt
    }

    fn evaluate_preset_switch(
        &mut self,
        request: &PresetSwitchRequest,
        approved: Option<Box<PendingPresetSwitch>>,
        window_size: Option<(f32, f32)>,
        peer_streams: &BTreeSet<PresetStream>,
        now: Instant,
    ) -> Result<GuardedPresetSwitchOutcome, String> {
        use GuardedPresetSwitchOutcome as Outcome;
        use PresetSwitchRequest as Request;

        let Some(preview) =
            self.preview_preset_switch(request, approved.as_deref(), window_size, peer_streams)
        else {
            return Ok(Outcome::Unavailable);
        };
        if !preview.affected.is_empty()
            && !approved
                .as_ref()
                .is_some_and(|p| preview.affected.is_subset(&p.preview.affected))
        {
            let prompt = self.present_preset_switch(request, preview, approved.is_some());
            return Ok(Outcome::NeedsConfirmation(prompt));
        }

        let PresetSwitchPreview {
            target, affected, ..
        } = preview;
        let local = self.plugins.window().window_id().0;
        let mut peer_stops: Vec<_> = affected
            .into_iter()
            .filter(|s| {
                s.window != local
                    && s.installation.is_some()
                    && s.installation == self.preset_installation(&s.plugin_id)
            })
            .collect();
        let attach_stops = |switched: &mut PresetSwitchOutcome| {
            peer_stops.retain(|s| switched.cleared_sidebar_plugins.contains(&s.plugin_id));
            if !peer_stops.is_empty() {
                switched.peer_stops = Some(Arc::new(PresetPeerStops(peer_stops)));
            }
        };
        let mut switched = match request {
            Request::Activate(_) | Request::Reapply => {
                self.switch_to_resolved_preset_inner(&target.id, Some(&target), window_size, now)
            }
            Request::Delete(id) => {
                return Ok(match self.delete_custom_preset(id, window_size, now)? {
                    Some(mut deleted) => {
                        if let Some(switched) = &mut deleted.fallback_switch {
                            attach_stops(switched);
                        }
                        Outcome::Deleted(Box::new(deleted))
                    }
                    None => Outcome::Unavailable,
                });
            }
            Request::Duplicate { name, .. } => {
                let id = self.workbench.presets.duplicate_as_custom(&target, name)?;
                self.switch_preset(&id, window_size, now)
                    .ok_or_else(|| "duplicated preset could not be activated".to_owned())?
            }
            Request::Save { .. } => {
                let id = self.workbench.presets.save_custom(target)?;
                self.switch_preset(&id, window_size, now)
                    .ok_or_else(|| "saved preset could not be activated".to_owned())?
            }
        };
        attach_stops(&mut switched);
        Ok(Outcome::Switched(Box::new(switched)))
    }

    /// Internal replay after a committed save, profile import or forced fallback.
    /// Interactive callers must go through the stream guard.
    pub(super) fn switch_preset(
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

    /// Deletes a custom preset; falls back cleanly to `"default"` if it was currently active.
    fn delete_custom_preset(
        &mut self,
        id: &str,
        window_size: Option<(f32, f32)>,
        now: Instant,
    ) -> Result<Option<PresetDeleteOutcome>, String> {
        let Some(deleted_name) = self.find_preset(id).map(|p| p.name) else {
            return Ok(None);
        };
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
            deleted_name,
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
        origin: (&str, [u8; 32]),
        active: bool,
        peer_streams: &BTreeSet<PresetStream>,
        window_size: Option<(f32, f32)>,
        now: Instant,
    ) -> Option<PresetSwitchOutcome> {
        if self.plugins.plugin_identity(plugin_id)? != origin {
            return None;
        }
        let target = if active {
            let preset = self.find_preset(&plugin_preset_id(plugin_id))?;
            if !self
                .plugins
                .is_plugin_preset_authorized_for_programmatic_activation(plugin_id, &preset)
            {
                return None;
            }
            preset
        } else {
            if parse_plugin_preset_id(&self.workbench.settings.active_preset) != Some(plugin_id) {
                return None;
            }
            self.find_preset("default")?
        };
        // A plugin can only switch itself. Even a fully authorized plugin
        // cannot approve the loss of a stream when leaving a user preset.
        if !self
            .affected_preset_streams(&target, peer_streams)
            .is_empty()
        {
            return None;
        }
        Some(self.switch_to_resolved_preset_inner(&target.id, Some(&target), window_size, now))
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
                        && !self.plugins.window().is_synced(src_pid)))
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
        // 0. Deferred `open_source` from a cold-startup custom preset awaiting plugin discovery.
        if let Some((src_pid, src_id)) = self.workbench.pending_startup_open_source.clone() {
            let source_ready = self
                .plugins
                .window()
                .media_sources()
                .iter()
                .any(|(pid, _, s)| *pid == src_pid && s.id == src_id);
            let still_loading = !source_ready
                && self
                    .is_plugin_source_still_loading(&src_pid, self.wants_plugin_enabled(&src_pid));
            if source_ready {
                self.workbench.pending_startup_open_source = None;
                let prev_mode = self.catalog.sidebar_mode();
                let (_, browse_out) =
                    self.browse_plugin_source(&src_pid, &src_id, None, None, None, now);
                self.catalog.restore_sidebar_mode(prev_mode);
                let active_id = self.workbench.settings.active_preset.clone();
                let active_name = self
                    .find_preset(&active_id)
                    .map(|p| p.localized_name(self.active_locale).to_owned())
                    .unwrap_or_else(|| active_id.clone());
                return Some(PresetSwitchOutcome {
                    active_preset_id: active_id,
                    active_preset_name: active_name,
                    cleared_sidebar_plugins: Vec::new(),
                    peer_stops: None,
                    command_errors: Vec::new(),
                    plugin_outcome: browse_out,
                    workbench: WorkbenchDomainChanges::changed(),
                });
            } else if still_loading {
                if self.is_plugin_dormant(&src_pid) {
                    let _ = self.activate_window_plugin(&src_pid);
                }
            } else {
                self.workbench.pending_startup_open_source = None;
            }
        }
        // 1. Deferred startup plugin preset awaiting plugin catalog/ready state.
        if let Some(wanted) = self.workbench.pending_startup_preset.clone() {
            if let Some(owner_pid) = parse_plugin_preset_id(&wanted)
                && self.wants_plugin_enabled(owner_pid)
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
                        let _ = self.activate_window_plugin(owner_pid);
                    }
                    return None;
                }
            }
            self.workbench.pending_startup_preset = None;
            return self.switch_preset("default", window_size, now);
        }

        // 2. Live active plugin preset disappeared (plugin disabled/uninstalled/removed via SetPresets).
        let owner = parse_plugin_preset_id(&self.workbench.settings.active_preset)?;
        let missing = self.plugins.window().preset_for(owner).is_none();
        if !self.wants_plugin_enabled(owner)
            || (missing && !self.plugins.is_plugin_attaching_or_loading(owner))
        {
            return self.switch_preset("default", window_size, now);
        }
        if missing && self.is_plugin_dormant(owner) {
            let owner = owner.to_owned();
            let _ = self.activate_window_plugin(&owner);
        }
        None
    }
}
