//! Plugin poll/tick, command/widget/modal/consent dispatch, enhancement & overlay
//! lifecycle reconciliation, stream side-effect coordination, and thumbnail fetch
//! forwarding on [`super::AppModel`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use iris_api::v2::{
    ComponentSlotSpec, ErrorCode, Id, SubtitleTransferSpec, enhance::Chapter as ApiChapter,
    source::SourceEntrySummary,
};
use iris_api::{DecorNode, PluginModal, SourceManageAction, WorkbenchSpec};
use iris_core::library::Kind;
use iris_core::ownership::ControlledStateKey;
use iris_core::store::AnnotationEdit;
use iris_plugin_host::{
    BeginSubtitleTranslationParams, Event as PluginEvent, PluginDiagnosticsSnapshot,
    PluginLifecycleSnapshot, PluginStatus, RegistryKind, SubtitleTransferGrant,
    ValidatedWorkbenchBundle,
};

use super::AppModel;
use crate::playback::{NowPlayingSnapshot, SessionPort};
use crate::plugins::{
    DialCancelReason, OpenUrlOutcome, PendingHostAnnotation, PluginBatchOutcome, PluginContext,
    PluginController, PluginGithubMirror, PluginPlaybackMutation, PluginSideEffect,
    WorkbenchExitReason,
};
use crate::workbench::WorkbenchDomainChanges;

impl<S: SessionPort> AppModel<S> {
    /// Releases automation ownership for any plugin that is no longer installed, enabled,
    /// or eligible (e.g. disabled via backup import/reset/sibling window, `Failed`, or
    /// `FaultSuspended`).
    pub(super) fn reconcile_automation_owners(&mut self) {
        let stale_owners: Vec<String> = {
            let ownership = self.playback.ownership();
            let list = self.plugins.list();
            let disabled_prefs = &self.workbench.settings.disabled_plugins;
            let mut owners = Vec::new();
            for key in ControlledStateKey::ALL {
                if let Some(owner) = ownership.active_owner(key) {
                    let disabled_in_prefs = disabled_prefs.iter().any(|d| d == &owner.plugin_id);
                    let still_eligible = !disabled_in_prefs
                        && list.iter().any(|info| {
                            info.id == owner.plugin_id
                                && info.enabled
                                && !matches!(
                                    info.status,
                                    PluginStatus::Disabled
                                        | PluginStatus::Failed(_)
                                        | PluginStatus::FaultSuspended
                                )
                        });
                    if !still_eligible && !owners.iter().any(|p| p == &owner.plugin_id) {
                        owners.push(owner.plugin_id.clone());
                    }
                }
            }
            owners
        };
        for pid in stale_owners {
            self.playback.release_automation_owner(&pid);
        }
    }

    /// Single-owner post-mutation reconciliation for every plugin batch outcome emitted by
    /// `AppModel`: reloads bookmarks, repairs removed plugin themes, and rebuilds directory
    /// rows exactly once so UI shells never re-run domain reconciliation or duplicate rebuilds.
    pub(super) fn reconcile_plugin_outcome(&mut self, out: &mut PluginBatchOutcome) {
        match out.playback_mutation.take() {
            Some(PluginPlaybackMutation::Resumed) => {
                out.claimed_playback = self.playback.reconcile_plugin_resume();
            }
            Some(PluginPlaybackMutation::Paused { superseded_unpause }) => {
                self.playback.note_explicit_pause_sent(superseded_unpause);
                self.playback.cancel_temporary_speed_boost(
                    crate::playback::SpeedBoostCancelReason::SuppressUntilRelease,
                );
                out.claimed_playback = false;
            }
            Some(PluginPlaybackMutation::Toggled {
                was_paused,
                was_ended,
            }) => {
                out.claimed_playback = self.playback.reconcile_plugin_toggle(was_paused, was_ended);
                if !was_paused && !was_ended {
                    self.playback.cancel_temporary_speed_boost(
                        crate::playback::SpeedBoostCancelReason::SuppressUntilRelease,
                    );
                }
            }
            Some(PluginPlaybackMutation::Stopped) => {
                self.playback.clear_playback_claim();
                self.playback.cancel_temporary_speed_boost(
                    crate::playback::SpeedBoostCancelReason::SuppressUntilRelease,
                );
                out.claimed_playback = false;
            }
            None => {}
        }
        if out.speed_mutated {
            self.playback.supersede_temporary_speed_boost();
        }
        if out.domain.locations_reloaded {
            self.catalog.reload_locations();
        }
        if out.status_changed
            || out.domain.uninstalled_changed
            || out.domain.catalog_changed
            || out.dirty_slots.sources
        {
            self.catalog.reconcile_queue_metadata(&self.plugins);
        }
        if out.status_changed || out.domain.uninstalled_changed {
            self.reconcile_automation_owners();
        }
        if out.domain.uninstalled_changed && self.reconcile_missing_plugin_theme() {
            out.domain.theme_changed = true;
        }
        if out.domain.annotations_changed {
            self.photo_edits.observe(self.catalog.store());
            if self.catalog.invalidate_photo_filter() {
                out.domain.catalog_changed = true;
            }
        }
        if out.domain.track_changed {
            self.playback.bump_all_subtitle_track_revisions(false);
            self.sync_subtitle_track_revisions_to_plugins();
        }
        if (out.domain.workbench_region_changed
            || out.status_changed
            || out.domain.uninstalled_changed)
            && let Some(exit) = self.reconcile_custom_workbench()
        {
            self.pending_workbench_exit = Some(exit);
        }
        if (out.domain.modal_changed && self.plugins.active_modal().is_some())
            || (out.domain.consent_changed && self.plugins.has_host_consent())
        {
            self.playback.cancel_temporary_speed_boost(
                crate::playback::SpeedBoostCancelReason::SuppressUntilRelease,
            );
            if let Some(wb) = self.custom_workbench.as_mut() {
                wb.cancel_interactions(DialCancelReason::ModalOpened);
            }
        }
        if out.domain.catalog_changed || out.domain.favorites_changed {
            self.rebuild_directory_rows();
        }
    }

    /// Returns static source entry summaries for enabled `MediaSource` plugins (including `Dormant` plugins).
    pub fn source_summaries(&self) -> Vec<(&str, &str, &[SourceEntrySummary])> {
        self.plugins.source_summaries()
    }

    /// Requests on-demand activation of a `Dormant` enabled plugin for this window.
    pub fn activate_plugin(&mut self, plugin_id: &str) -> Result<(), ErrorCode> {
        if self.plugins.window().has_dynamic_components(plugin_id) {
            return self.set_component_native(plugin_id, true);
        }
        self.plugins.activate_plugin(plugin_id)
    }

    /// Releases this window's active UI dependency on `plugin_id`.
    pub fn release_plugin_ui(&self, plugin_id: &str) -> Result<(), ErrorCode> {
        self.plugins.release_plugin_ui(plugin_id)
    }

    /// Requests a single explicit manual retry for a `FaultSuspended` or auto-paused plugin.
    pub fn retry_suspended_plugin(&self, plugin_id: &str) -> Result<(), ErrorCode> {
        self.plugins.retry_suspended_plugin(plugin_id)
    }

    /// Lists enabled plugins declaring a declarative custom workbench.
    pub fn workbenches(&self) -> Vec<(&str, &str, &WorkbenchSpec)> {
        self.plugins.workbenches()
    }

    /// Returns the validated immutable workbench bundle for `plugin_id`, if available.
    pub fn workbench_bundle(&self, plugin_id: &str) -> Option<Arc<ValidatedWorkbenchBundle>> {
        self.plugins.workbench_bundle(plugin_id)
    }

    pub fn mount_component(
        &mut self,
        instance: Id,
        generation: u64,
        key: &iris_plugin_host::ComponentKey,
    ) -> Result<(), ErrorCode> {
        if self
            .active_custom_workbench()
            .is_none_or(|wb| wb.workbench_instance_id != instance)
            || !self.plugin_surface_visible(&key.plugin)
            || !self.plugins.playback_controls_visible(&key.plugin)
        {
            return Err(ErrorCode::StaleHandle);
        }
        self.plugins
            .component_window()?
            .mount_component(instance, generation, key)
    }
    pub fn unmount_component(&mut self, generation: u64) {
        if let Ok(window) = self.plugins.component_window() {
            window.unmount_component(generation);
        }
    }
    pub fn invoke_component(
        &mut self,
        generation: u64,
        key: &iris_plugin_host::ComponentKey,
        target: &str,
        input: iris_api::v2::ComponentInput,
    ) -> Result<(), ErrorCode> {
        if !self.plugin_surface_visible(&key.plugin)
            || !self.plugins.playback_controls_visible(&key.plugin)
        {
            return Err(ErrorCode::Denied);
        }
        self.plugins
            .component_window()?
            .invoke_component(generation, key, target, input)
    }
    pub fn set_component_native(&mut self, plugin: &str, active: bool) -> Result<(), ErrorCode> {
        self.plugins
            .component_window()?
            .set_component_native(plugin, active)
    }

    /// Lists validated component slots contributed by enabled plugins.
    pub fn component_slots(
        &self,
        slot_kind: Option<&str>,
    ) -> Vec<(&str, &ComponentSlotSpec, Arc<ValidatedWorkbenchBundle>)> {
        self.plugins.component_slots(slot_kind)
    }

    /// Lists enabled plugins authorized for scoped subtitle translation.
    pub fn subtitle_translators(&self) -> Vec<(&str, &str, &SubtitleTransferSpec)> {
        self.plugins.subtitle_translators()
    }

    /// Content-addressed immutable package asset lookup strictly keyed by
    /// `(installation_id, content_digest, normalized_path)`.
    pub fn load_plugin_asset(
        &self,
        installation_id: &str,
        content_digest: [u8; 32],
        normalized_path: &str,
    ) -> Option<Arc<[u8]>> {
        self.plugins
            .load_plugin_asset(installation_id, content_digest, normalized_path)
    }

    /// Only the selected workbench can submit a region refresh.
    pub fn request_workbench_region(
        &mut self,
        plugin_id: &str,
        region_id: &str,
        canvas_size: [f32; 2],
        duration_secs: f64,
        chapters: &[ApiChapter],
    ) -> Result<(), ErrorCode> {
        let instance = self
            .active_custom_workbench()
            .filter(|wb| wb.plugin_id == plugin_id)
            .ok_or(ErrorCode::StaleHandle)?
            .workbench_instance_id;
        self.plugins.request_workbench_region(
            instance,
            plugin_id,
            region_id,
            canvas_size,
            duration_secs,
            chapters,
        )
    }

    /// Returns the currently active decorative nodes for `(plugin_id, region_id)`.
    pub fn workbench_region_nodes(&self, plugin_id: &str, region_id: &str) -> &[DecorNode] {
        self.plugins.workbench_region_nodes(plugin_id, region_id)
    }

    /// Starts a scoped, single-use subtitle translation request immediately on `WindowSession`.
    pub fn begin_subtitle_translation(
        &mut self,
        params: BeginSubtitleTranslationParams,
    ) -> Result<SubtitleTransferGrant, ErrorCode> {
        self.plugins.begin_subtitle_translation(params)
    }

    /// Starts a scoped subtitle translation request if `Ready`, or wakes a `Dormant`/`Loading`
    /// translator via a [`crate::plugins::ScopedPendingIntent`].
    pub fn request_subtitle_translation(
        &mut self,
        params: BeginSubtitleTranslationParams,
        now: Instant,
    ) -> Result<Option<SubtitleTransferGrant>, ErrorCode> {
        self.plugins.request_subtitle_translation(params, now)
    }

    /// Explicitly revokes an active subtitle translation grant.
    pub fn revoke_subtitle_translation(&self, grant_id: Id) -> bool {
        self.plugins.revoke_subtitle_translation(grant_id)
    }

    /// Returns atomic plugin lifecycle counters from the underlying `PluginHost`.
    pub fn plugin_lifecycle_telemetry(&self) -> PluginLifecycleSnapshot {
        self.plugins.telemetry()
    }

    fn run_plugin_outcome(
        &mut self,
        f: impl FnOnce(&mut PluginController, PluginContext<'_, S>) -> PluginBatchOutcome,
    ) -> PluginBatchOutcome {
        let mut out = self.with_plugin_ctx(f);
        self.reconcile_plugin_outcome(&mut out);
        out
    }

    pub fn poll_plugins(&mut self, now: Instant) -> (PluginBatchOutcome, WorkbenchDomainChanges) {
        let mut out = self.with_plugin_ctx(|ctrl, ctx| ctrl.poll(ctx, now));
        let mut wb = WorkbenchDomainChanges::empty();
        if out.domain.uninstalled_changed {
            let mut fallback = PluginBatchOutcome::default();
            for effect in &out.effects {
                if let PluginSideEffect::PluginUninstalled(id) = effect {
                    wb.merge(self.finish_plugin_uninstall(id, now, &mut fallback));
                }
            }
            out.merge(fallback);
        }
        self.reconcile_plugin_outcome(&mut out);
        (out, wb)
    }

    pub fn maybe_tick_plugins(&mut self, now: Instant) -> PluginBatchOutcome {
        if !self.plugins.is_tick_due(now) {
            return PluginBatchOutcome::default();
        }
        self.run_plugin_outcome(|ctrl, ctx| ctrl.maybe_tick(ctx, now))
    }

    pub fn set_window_fullscreen(&mut self, fullscreen: bool) {
        self.plugins.set_window_fullscreen(fullscreen);
    }

    pub fn broadcast_plugin_state_changed(&mut self, now: Instant) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| ctrl.broadcast_state_changed(ctx, now))
    }

    pub fn broadcast_plugin_media_closed(&mut self, now: Instant) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| ctrl.broadcast_media_closed(ctx, now))
    }

    pub fn broadcast_plugin_media_ended(&mut self, now: Instant) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| ctrl.broadcast_media_ended(ctx, now))
    }

    pub fn broadcast_plugin_seeked(&mut self, position: f64, now: Instant) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| ctrl.broadcast_seeked(ctx, position, now))
    }

    pub fn broadcast_plugin_workspace_changed(&mut self, now: Instant) -> PluginBatchOutcome {
        self.sync_plugin_workspace_fields();
        if !self.plugins.is_workspace_event_dirty() {
            return PluginBatchOutcome::default();
        }
        self.run_plugin_outcome(|ctrl, ctx| ctrl.broadcast_workspace_changed(ctx, now))
    }

    pub fn broadcast_plugin_queue_changed(&mut self, now: Instant) -> PluginBatchOutcome {
        self.sync_plugin_queue_fields();
        if !self.plugins.is_queue_event_dirty() {
            return PluginBatchOutcome::default();
        }
        self.run_plugin_outcome(|ctrl, ctx| ctrl.broadcast_queue_changed(ctx, now))
    }

    pub fn broadcast_plugin_event(
        &mut self,
        event: PluginEvent,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| ctrl.broadcast(ctx, event, now))
    }

    pub fn announce_plugin_media_if_loaded(&mut self, now: Instant) -> PluginBatchOutcome {
        // The plugin generation advances before prepare. A late Loaded for
        // the old entry must not consume the new entry's one MediaOpened.
        if self.has_media_load_pending() {
            return PluginBatchOutcome::default();
        }
        self.run_plugin_outcome(|ctrl, ctx| ctrl.announce_media_if_loaded(ctx, now))
    }

    pub fn reconcile_plugin_lifetimes(&mut self, now: Instant) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| ctrl.reconcile_lifetimes(ctx, now))
    }

    pub fn reconcile_plugin_enhancements(&mut self, now: Instant) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| ctrl.reconcile_enhancements(ctx, now))
    }

    pub fn change_timed_text(&mut self, key: u64, delta_ms: Option<i64>) -> bool {
        !self.workbench.settings.privacy_mode && self.plugins.change_timed_text(key, delta_ms)
    }

    pub fn sync_overlay_clock(&mut self, now: Instant) -> PluginBatchOutcome {
        let mut out = self
            .plugins
            .sync_overlay_clock(self.playback.session(), now);
        self.reconcile_plugin_outcome(&mut out);
        out
    }

    pub fn advance_plugin_seek(&mut self, now: Instant) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| ctrl.advance_seek(ctx, now))
    }

    pub fn update_overlay_window(&mut self, now: Instant) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| ctrl.update_overlay_window(ctx, now))
    }

    pub fn step_timed_overlay_frame(&mut self, now: Instant) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| ctrl.step_timed_overlay_frame(ctx, now))
    }

    pub fn advance_plugin_media(&mut self) -> (bool, PluginBatchOutcome) {
        let (ok, mut out) = self.plugins.advance_media(self.playback.session_mut());
        self.reconcile_plugin_outcome(&mut out);
        (ok, out)
    }

    /// Applies playback/catalog state transitions implied by a single [`PluginSideEffect`],
    /// returning `(loading_generation_to_schedule, now_playing_update)`.
    pub fn apply_plugin_media_side_effect(
        &mut self,
        effect: &PluginSideEffect,
        now: Instant,
    ) -> (Option<u64>, Option<Option<NowPlayingSnapshot>>) {
        match effect {
            PluginSideEffect::MediaResolveStarted => {
                self.catalog.cancel_remote_load();
                let generation = self.playback.begin_plugin_resolve();
                let np = self.playback.poll_now_playing(true, now);
                (Some(generation), np)
            }
            PluginSideEffect::MediaLoadCancelled => {
                self.plugins.catalog_visits.cancel_in_flight_play();
                let _ = self.playback.cancel_in_flight_load(true);
                (None, None)
            }
            PluginSideEffect::MediaOpenSucceeded => {
                self.catalog.cancel_remote_load();
                self.playback.commit_media_open_generation();
                self.prepare_opened_media();
                (None, None)
            }
            PluginSideEffect::MediaOpenFailed { .. } => {
                self.catalog.cancel_remote_load();
                self.plugins.catalog_visits.cancel_in_flight_play();
                self.playback.commit_media_open_generation();
                let np = self.playback.on_media_open_failed(now);
                (None, np)
            }
            PluginSideEffect::PlaybackStopped => {
                self.queue_stop_after_current = false;
                self.playback.on_media_stopped();
                self.plugins
                    .replace_subtitle_track_revisions(std::iter::empty());
                self.rebuild_directory_rows();
                if let Some(wb) = self.custom_workbench.as_mut() {
                    wb.cancel_interactions(DialCancelReason::MediaChanged);
                }
                self.plugins.catalog_visits.cancel_in_flight_play();
                (None, None)
            }
            _ => (None, None),
        }
    }

    pub fn browse_workbench_visit(
        &mut self,
        visit: u64,
        cursor: Option<String>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = self.plugins.browse_visit(visit, cursor, now);
        self.reconcile_plugin_outcome(&mut out);
        out
    }

    pub fn resolve_visit_entry(
        &mut self,
        visit: u64,
        key: &crate::plugins::CatalogEntryKey,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.resolve_visit_entry_with_start(visit, key, None, now)
    }

    pub fn resolve_visit_entry_with_start(
        &mut self,
        visit: u64,
        key: &crate::plugins::CatalogEntryKey,
        start: Option<iris_api::v2::source::PlaybackStart>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let Some(v) = self.plugins.catalog_visits.visit(visit) else {
            return PluginBatchOutcome::default();
        };
        let Some(row) = v.find_entry(key).filter(|r| r.entry.is_playable()) else {
            return PluginBatchOutcome::default();
        };
        let pid = v.plugin_id.clone();
        if !self
            .plugins
            .plugin_identity(&pid)
            .is_some_and(|(installation, _)| installation == key.provider_installation_id)
        {
            return PluginBatchOutcome::default();
        }
        let folder = v.folder_id.clone();
        let item = row.entry.as_playlist_entry(&key.source_id);
        let entry_id = item.entry_id.clone();
        let title = Some(item.title.clone());
        let intent = crate::plugins::ResolveIntent {
            start,
            entry_variants: item.variants,
            origin: crate::plugins::PlaybackOrigin::Selection {
                row: key.distinct_row(&pid, &entry_id),
                details: item.details.map(Box::new),
            },
        };
        self.run_plugin_outcome(|ctrl, ctx| {
            ctrl.resolve_in_folder_with_intent(
                ctx,
                crate::plugins::ResolveEntryParams {
                    plugin_id: &pid,
                    source_id: &key.source_id,
                    entry_id: &entry_id,
                    title,
                    variant: None,
                },
                folder,
                intent,
                now,
            )
        })
    }

    pub fn open_plugin_item(
        &mut self,
        params: crate::plugins::ResolveEntryParams<'_>,
        row: Option<Box<iris_core::media_uri::MediaUri>>,
        start: Option<iris_api::v2::source::PlaybackStart>,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| ctrl.resolve_source_item(ctx, params, row, start, now))
    }

    pub fn play_playlist_occurrence(&mut self, index: usize, now: Instant) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| ctrl.resolve_playlist_occurrence(ctx, index, now))
    }

    pub fn cancel_playback_group(&mut self) -> bool {
        self.plugins.cancel_playback_group()
    }

    pub fn begin_playback_group(
        &mut self,
        visit: u64,
        key: &crate::plugins::CatalogEntryKey,
        start: Option<iris_api::v2::source::PlaybackStart>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = self.plugins.begin_playback_group(visit, key, start, now);
        self.reconcile_plugin_outcome(&mut out);
        out
    }

    pub fn resolve_plugin_uri(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        entry_id: &str,
        title: Option<String>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let uri = iris_core::media_uri::MediaUri::Plugin {
            plugin_id: plugin_id.into(),
            source_id: source_id.into(),
            entry_id: entry_id.into(),
        };
        let params = crate::plugins::ResolveEntryParams {
            plugin_id,
            source_id,
            entry_id,
            title,
            variant: None,
        };
        if !self.catalog.is_queue_active(Some(&uri)) {
            return self.open_plugin_item(params, None, None, now);
        }
        let (entry_variants, details, folder) = self
            .catalog
            .queue_visit_metadata(&self.plugins, &uri)
            .map(|(item, folder)| {
                (
                    item.variants.clone(),
                    item.details.clone().map(Box::new),
                    folder.map(str::to_owned),
                )
            })
            .unwrap_or_default();
        let intent = crate::plugins::ResolveIntent {
            origin: crate::plugins::PlaybackOrigin::Queue {
                interrupted: self.catalog.is_queue_interruption(&uri),
                details,
            },
            entry_variants,
            ..Default::default()
        };
        self.run_plugin_outcome(|ctrl, ctx| {
            ctrl.resolve_in_folder_with_intent(ctx, params, folder, intent, now)
        })
    }

    pub fn switch_stream_variant(
        &mut self,
        variant_id: &str,
        now: Instant,
    ) -> Option<PluginBatchOutcome> {
        let mut out =
            self.with_plugin_ctx(|ctrl, ctx| ctrl.switch_stream_variant(ctx, variant_id, now))?;
        self.reconcile_plugin_outcome(&mut out);
        Some(out)
    }

    pub fn open_user_url(
        &mut self,
        url: &str,
        selected: &str,
        now: Instant,
    ) -> (OpenUrlOutcome, PluginBatchOutcome) {
        let (res, mut out) =
            self.with_plugin_ctx(|ctrl, ctx| ctrl.open_user_url(ctx, url, selected, now));
        self.reconcile_plugin_outcome(&mut out);
        (res, out)
    }

    pub fn retry_stream(&mut self, now: Instant) -> Option<PluginBatchOutcome> {
        let mut out = self.with_plugin_ctx(|ctrl, ctx| ctrl.retry_stream(ctx, now))?;
        self.reconcile_plugin_outcome(&mut out);
        Some(out)
    }

    pub fn on_source_request_timeout(
        &mut self,
        plugin_id: &str,
        request_id: Id,
    ) -> PluginBatchOutcome {
        let plugins = &mut self.plugins;
        let mut out = self.catalog.with_plugin_parts(|_, active_source| {
            plugins.on_source_request_timeout(active_source, plugin_id, request_id)
        });
        self.reconcile_plugin_outcome(&mut out);
        out
    }

    pub fn invoke_plugin_command(
        &mut self,
        plugin_id: &str,
        command_id: &str,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| ctrl.invoke_command(ctx, plugin_id, command_id, now))
    }

    pub fn invoke_plugin_widget_action(
        &mut self,
        plugin_id: &str,
        action_id: &str,
        value: Option<String>,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| {
            ctrl.invoke_widget_action(ctx, plugin_id, action_id, value, now)
        })
    }

    pub fn invoke_plugin_source_entry_action(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        folder_id: Option<String>,
        entry_id: &str,
        action_id: &str,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| {
            ctrl.invoke_source_entry_action(
                ctx,
                crate::plugins::SourceEntryActionParams {
                    plugin_id,
                    source_id,
                    folder_id,
                    entry_id,
                    action_id,
                },
                now,
            )
        })
    }

    pub fn fire_view_timer_tick(
        &mut self,
        plugin_id: &str,
        action_id: &str,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| {
            ctrl.fire_view_timer_tick(ctx, plugin_id, action_id, now)
        })
    }

    pub fn submit_active_plugin_modal(
        &mut self,
        action: Option<String>,
        collect_values: impl FnOnce(&str, &PluginModal) -> BTreeMap<String, String>,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| {
            ctrl.submit_active_modal(ctx, action, collect_values, now)
        })
    }

    pub fn cancel_active_plugin_modal(&mut self, now: Instant) -> Option<PluginBatchOutcome> {
        let mut out = self.with_plugin_ctx(|ctrl, ctx| ctrl.cancel_active_modal(ctx, now))?;
        self.reconcile_plugin_outcome(&mut out);
        Some(out)
    }

    pub fn plugin_modal_edited(&mut self) {
        self.plugins.modal_mut().on_edit();
    }

    pub fn take_plugin_modal_focus_pending(&mut self) -> bool {
        self.plugins.modal_mut().take_focus_pending()
    }

    pub fn mark_plugin_modal_focus_pending(&mut self) {
        self.plugins.modal_mut().mark_focus_pending();
    }

    /// Local dev-folder sideload and hot reload are available: the user turned on
    /// developer mode in settings, or this is a debug / `devtools` build (where
    /// `IRIS_CONTROL` and `scripts/iris-plugin.py` drive them). Each sideload still
    /// goes through the standard Host Permission Review.
    pub fn plugin_developer_mode_enabled(&self) -> bool {
        dev_mode_allowed(
            cfg!(any(debug_assertions, feature = "devtools")),
            self.settings().plugin_developer_mode,
        )
    }

    /// Submits a local plugin development directory (or `.irisplugin` archive) for
    /// standard Host Permission Review.
    pub fn plugin_dev_review_path(
        &mut self,
        path: PathBuf,
    ) -> (Result<Id, ErrorCode>, PluginBatchOutcome) {
        let mut out = PluginBatchOutcome::default();
        if !self.plugin_developer_mode_enabled() {
            return (Err(ErrorCode::Denied), out);
        }
        let res = self.plugins.window().dev_review_path(path);
        match res {
            Ok(_) => out.push_toast(
                self.active_locale
                    .pick("正在验证本地开发插件…", "Verifying local dev plugin…"),
                false,
            ),
            Err(error) => {
                log::warn!("dev plugin review rejected: {error:?}");
                let prefix = self
                    .active_locale
                    .pick("无法审核开发插件", "Cannot review dev plugin");
                out.push_toast(
                    format!(
                        "{prefix} · {}",
                        crate::i18n::error_code_label(self.active_locale, error)
                    ),
                    true,
                );
            }
        }
        self.reconcile_plugin_outcome(&mut out);
        (res, out)
    }

    /// Triggers a developer-mode hot-reload for `plugin_id` from `path` (or its
    /// remembered in-memory dev source path when `path` is `None`).
    pub fn plugin_dev_reload(
        &mut self,
        plugin_id: &str,
        path: Option<PathBuf>,
    ) -> (Result<(), ErrorCode>, PluginBatchOutcome) {
        let mut out = PluginBatchOutcome::default();
        if !self.plugin_developer_mode_enabled() {
            return (Err(ErrorCode::Denied), out);
        }
        let res = self.plugins.window().dev_reload(plugin_id, path);
        match res {
            Ok(()) => {
                let msg = match self.active_locale {
                    iris_core::locale::UiLocale::ZhHans => format!("正在热重载 {plugin_id}…"),
                    iris_core::locale::UiLocale::En => format!("Hot-reloading {plugin_id}…"),
                };
                out.push_toast(msg, false);
            }
            Err(error) => {
                log::warn!("dev plugin reload rejected for {plugin_id}: {error:?}");
                let err_label = crate::i18n::error_code_label(self.active_locale, error);
                let msg = match self.active_locale {
                    iris_core::locale::UiLocale::ZhHans => {
                        format!("无法热重载 {plugin_id} · {err_label}")
                    }
                    iris_core::locale::UiLocale::En => {
                        format!("Cannot hot-reload {plugin_id} · {err_label}")
                    }
                };
                out.push_toast(msg, true);
            }
        }
        self.reconcile_plugin_outcome(&mut out);
        (res, out)
    }

    /// Returns the in-memory local dev source path currently associated with `plugin_id`.
    pub fn plugin_dev_source_path(&self, plugin_id: &str) -> Option<PathBuf> {
        if !self.plugin_developer_mode_enabled() {
            return None;
        }
        self.plugins.window().dev_source_path(plugin_id)
    }

    pub fn review_plugin_package(&mut self, path: PathBuf) -> PluginBatchOutcome {
        let mut out = self.plugins.review_package_path(path);
        self.reconcile_plugin_outcome(&mut out);
        out
    }

    pub fn install_plugin_from_github(
        &mut self,
        raw_spec: &str,
    ) -> Result<PluginBatchOutcome, String> {
        let _ = iris_plugin_host::GithubPluginSpec::parse_for(raw_spec, self.active_locale)?;
        if self.plugins.is_github_installing().is_some() {
            return Err(self
                .active_locale
                .pick(
                    "已有 GitHub 插件正在下载或等待审核，请稍候",
                    "Another GitHub plugin download or review is already in progress",
                )
                .to_owned());
        }
        let mut out = self.plugins.install_plugin_from_github(raw_spec)?;
        self.reconcile_plugin_outcome(&mut out);
        Ok(out)
    }

    pub fn refresh_plugin_directory(&mut self) -> bool {
        iris_plugin_host::PluginRegistry::set_error_locale(self.active_locale);
        self.plugins.refresh_plugin_directory()
    }

    pub fn set_plugin_directory_category(&mut self, category: Option<RegistryKind>) {
        self.plugins.set_plugin_directory_category(category);
    }

    pub fn install_registry_entry(
        &mut self,
        entry_id: &str,
        host_version: &str,
    ) -> Result<PluginBatchOutcome, String> {
        let mut out = self
            .plugins
            .install_registry_entry(entry_id, host_version)?;
        self.reconcile_plugin_outcome(&mut out);
        Ok(out)
    }

    pub fn check_github_plugin_updates(
        &mut self,
        manual: bool,
        only_plugin: Option<&str>,
        now: Instant,
    ) -> (bool, usize) {
        self.plugins.check_github_updates(manual, only_plugin, now)
    }

    pub fn set_plugin_github_policy(
        &mut self,
        plugin_id: &str,
        auto_update: bool,
        unpin: bool,
    ) -> PluginBatchOutcome {
        let mut out = self
            .plugins
            .set_plugin_github_policy(plugin_id, auto_update, unpin);
        self.reconcile_plugin_outcome(&mut out);
        out
    }

    pub fn open_plugin_github_review(&mut self, plugin_id: &str) -> PluginBatchOutcome {
        let mut out = self.plugins.open_plugin_github_review(plugin_id);
        self.reconcile_plugin_outcome(&mut out);
        out
    }

    pub fn active_playing_plugin_ids(&self) -> BTreeSet<String> {
        self.plugins
            .active_playing_plugin_ids(self.playback.session())
    }

    pub fn drain_shared_github_updater_events(
        &mut self,
        active_plugins_elsewhere: &BTreeSet<String>,
    ) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| {
            ctrl.drain_shared_github_updater_events(ctx, active_plugins_elsewhere)
        })
    }

    pub fn flush_shared_idle_github_updates(
        &mut self,
        active_plugins_elsewhere: &BTreeSet<String>,
    ) -> PluginBatchOutcome {
        let mut out = self
            .plugins
            .flush_shared_idle_github_updates(self.playback.session(), active_plugins_elsewhere);
        self.reconcile_plugin_outcome(&mut out);
        out
    }

    pub fn export_plugin_github_mirror(&self) -> PluginGithubMirror {
        self.plugins.export_github_mirror()
    }

    pub fn apply_plugin_github_mirror(&mut self, mirror: &PluginGithubMirror) -> bool {
        self.plugins.apply_github_mirror(mirror)
    }

    pub fn approve_host_consent(&mut self) -> PluginBatchOutcome {
        let mut out = self.plugins.approve_host_consent();
        self.reconcile_plugin_outcome(&mut out);
        out
    }

    pub fn cancel_host_consent(&mut self) -> PluginBatchOutcome {
        let mut out = self.plugins.cancel_host_consent();
        self.reconcile_plugin_outcome(&mut out);
        out
    }

    pub fn toggle_insecure_auth(&mut self, origin_id: Id) -> bool {
        self.plugins.toggle_insecure_auth(origin_id)
    }

    pub fn toggle_keep_identity(&mut self, review_id: Id) -> bool {
        self.plugins.toggle_keep_identity(review_id)
    }

    pub fn toggle_plugin_enabled(
        &mut self,
        id: &str,
        enabled: bool,
        now: Instant,
    ) -> (PluginBatchOutcome, WorkbenchDomainChanges) {
        if !enabled {
            self.playback.release_automation_owner(id);
            if self
                .custom_workbench
                .as_ref()
                .is_some_and(|wb| wb.plugin_id == id)
            {
                self.exit_and_stash_custom_workbench(WorkbenchExitReason::PluginDisabled);
            }
        }
        self.workbench.set_plugin_enabled_preference(id, enabled);
        let out =
            self.run_plugin_outcome(|ctrl, ctx| ctrl.toggle_plugin_enabled(ctx, id, enabled, now));
        let mut wb = WorkbenchDomainChanges::changed();
        if out.dirty_slots.theme || out.domain.theme_changed {
            wb.theme_changed = true;
            wb.layout_changed = true;
        }
        (out, wb)
    }

    pub fn uninstall_plugin(
        &mut self,
        id: &str,
        keep_data: bool,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| ctrl.uninstall_plugin(ctx, id, keep_data, now).1)
    }

    fn finish_plugin_uninstall(
        &mut self,
        id: &str,
        now: Instant,
        out: &mut PluginBatchOutcome,
    ) -> WorkbenchDomainChanges {
        self.playback.release_automation_owner(id);
        self.approved_custom_workbenches.remove(id);
        if self
            .custom_workbench
            .as_ref()
            .is_some_and(|wb| wb.plugin_id == id)
        {
            self.exit_and_stash_custom_workbench(WorkbenchExitReason::PluginUninstalled);
        }
        let mut wb = WorkbenchDomainChanges::empty();
        // If the uninstalled plugin owned the active (or pending startup) plugin preset, fall back
        // to `"default"` BEFORE `on_plugin_uninstalled` checks `settings.theme_id` so the user's
        // personal `baseline.theme_id` (e.g. `"nord"`) is restored cleanly instead of being
        // overwritten with `"graphite"`.
        let owned_active =
            iris_core::preset::parse_plugin_preset_id(&self.workbench.settings.active_preset)
                == Some(id);
        let owned_pending = self
            .workbench
            .pending_startup_preset
            .as_deref()
            .and_then(iris_core::preset::parse_plugin_preset_id)
            == Some(id);
        if self
            .workbench
            .pending_startup_open_source
            .as_ref()
            .is_some_and(|(pid, _)| pid == id)
        {
            self.workbench.pending_startup_open_source = None;
        }
        if owned_active || owned_pending {
            self.workbench.pending_startup_preset = None;
            if let Some(fallback) = self.switch_preset("default", None, now) {
                out.merge(fallback.plugin_outcome);
                wb.merge(fallback.workbench);
            }
        }
        let uninstall_wb = self.workbench.on_plugin_uninstalled(id);
        wb.merge(uninstall_wb);
        if wb.theme_changed {
            let _ = self.reconcile_selected_theme(false);
            out.domain.theme_changed = true;
        }
        wb
    }

    pub fn reload_plugins(&mut self, now: Instant) -> (Vec<String>, PluginBatchOutcome) {
        let disabled = self.workbench.settings.disabled_plugins.clone();
        let (ids, mut out) =
            self.with_plugin_ctx(|ctrl, ctx| ctrl.reload_plugins(ctx, &disabled, now));
        self.reconcile_plugin_outcome(&mut out);
        (ids, out)
    }

    pub fn plugin_diagnostics(&self, plugin_id: &str) -> PluginDiagnosticsSnapshot {
        self.plugins.plugin_diagnostics(plugin_id)
    }

    pub fn clear_plugin_diagnostics(&self, plugin_id: &str) {
        self.plugins.clear_plugin_diagnostics(plugin_id);
    }

    pub fn format_plugin_diagnostics(&self, plugin_id: &str) -> String {
        self.plugins.format_plugin_diagnostics(plugin_id)
    }

    pub fn manage_plugin_source(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        action: SourceManageAction,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, ctx| {
            ctrl.manage_source(ctx, plugin_id, source_id, action, now)
        })
    }

    /// The inspector and the filmstrip share this rule with host reads and edits.
    /// A session-only identity can outlive the privacy setting that created it.
    pub fn can_access_photo_annotations(&self) -> bool {
        let player = self.playback.session();
        player.kind() == Some(Kind::Photo)
            && self.playback.failed_photo().is_none()
            && !self.settings().privacy_mode
            && player.may_share_current_identity()
    }

    pub fn begin_host_annotation(
        &mut self,
        edit: Option<AnnotationEdit>,
    ) -> Result<Option<PendingHostAnnotation>, PluginBatchOutcome> {
        let player = self.playback.session();
        let rejecting = matches!(edit, Some(AnnotationEdit::Rejected { .. }));
        if player.kind() == Some(Kind::Photo) || rejecting {
            let loc = self.plugins.locale();
            let allowed = if rejecting {
                self.can_cull_photos()
            } else {
                self.can_access_photo_annotations()
            };
            let unavailable = if !allowed {
                if edit.is_none() {
                    return Ok(None);
                }
                Some(loc.pick(
                    "当前照片无法保存标记",
                    "Annotations are unavailable for this photo",
                ))
            } else if edit.is_some() && self.has_media_load_pending() {
                Some(loc.pick("照片切换中，请稍后标记", "Wait for the next photo to load"))
            } else if edit.is_some() && (player.is_failed() || !player.is_loaded()) {
                Some(loc.pick("请先成功打开照片再标记", "Load the photo before marking it"))
            } else {
                None
            };
            if let Some(message) = unavailable {
                let mut out = PluginBatchOutcome::default();
                out.push_toast(message, false);
                return Err(out);
            }
        }
        match self
            .catalog
            .begin_host_annotation(&mut self.plugins, player, edit)
        {
            Ok(Some(mut job)) => {
                self.guard_local_photo_edit(&mut job);
                Ok(Some(job))
            }
            Ok(None) => Ok(None),
            Err(mut out) => {
                self.reconcile_plugin_outcome(&mut out);
                Err(out)
            }
        }
    }
}

/// Pure gate backing [`AppModel::plugin_developer_mode_enabled`] so the release-mode
/// denial branch (`is_dev_build == false, setting == false`) is unit-testable under debug builds.
pub(crate) const fn dev_mode_allowed(is_dev_build: bool, setting: bool) -> bool {
    is_dev_build || setting
}

#[cfg(test)]
mod tests {
    use super::dev_mode_allowed;

    #[test]
    fn dev_mode_allowed_enforces_setting_in_release_builds() {
        assert!(!dev_mode_allowed(false, false));
        assert!(dev_mode_allowed(false, true));
        assert!(dev_mode_allowed(true, false));
        assert!(dev_mode_allowed(true, true));
    }
}
