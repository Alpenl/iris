//! Plugin poll/tick, command/widget/modal/consent dispatch, enhancement & overlay
//! lifecycle reconciliation, stream side-effect coordination, and thumbnail fetch
//! forwarding on [`super::AppModel`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Instant;

use iris_api::v2::{ErrorCode, Id, enhance::Chapter as ApiChapter};
use iris_api::{PluginModal, SourceManageAction};
use iris_core::library::Kind;
use iris_core::store::AnnotationEdit;

use super::AppModel;
use crate::playback::{MediaOpenIntent, NowPlayingSnapshot, SessionPort};
use crate::plugins::{
    DialCancelReason, OpenUrlOutcome, PendingHostAnnotation, PluginBatchOutcome, PluginContext,
    PluginController, PluginPlaybackMutation, PluginSideEffect, WorkbenchExitReason,
};
use crate::workbench::WorkbenchDomainChanges;

impl<S: SessionPort> AppModel<S> {
    /// Releases automation ownership for any plugin that is no longer installed, enabled,
    /// or eligible (e.g. disabled via backup import/reset/sibling window, `Failed`, or
    /// `FaultSuspended`).
    pub(super) fn reconcile_automation_owners(&mut self) {
        let disabled = &self.workbench.settings.disabled_plugins;
        self.playback.retain_automation_owners(|key, owner| {
            !disabled.contains(&owner.plugin_id) && self.plugins.holds_automation_grant(key, owner)
        });
    }

    /// Single-owner post-mutation reconciliation for every plugin batch outcome emitted by
    /// `AppModel`: reloads bookmarks, repairs removed plugin themes, and rebuilds directory
    /// rows exactly once so UI shells never re-run domain reconciliation or duplicate rebuilds.
    pub(super) fn reconcile_plugin_outcome(&mut self, out: &mut PluginBatchOutcome) {
        // Replacing a scoped stream can release its decoder without a Loaded
        // or Error event. Its queue position expires with that admission.
        if let Some(uri @ iris_core::media_uri::MediaUri::Plugin { .. }) =
            self.catalog.queue().admitted_selection()
            && self.plugins.opening_origin(uri).is_none()
        {
            self.catalog.discard_opening_native();
        }
        if matches!(
            out.playback_mutation,
            Some(PluginPlaybackMutation::Paused | PluginPlaybackMutation::Stopped)
        ) {
            if out.playback_mutation == Some(PluginPlaybackMutation::Stopped) {
                self.playback.clear_playback_claim();
            }
            self.playback.cancel_temporary_speed_boost(
                crate::playback::SpeedBoostCancelReason::SuppressUntilRelease,
            );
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
            if let Some(wb) = &mut self.custom_workbench {
                wb.pages
                    .retain_visits(|id| self.plugins.catalog_visits.visit(id).is_some());
            }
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
            self.playback.bump_all_subtitle_track_revisions();
            self.sync_subtitle_track_revisions_to_plugins();
        }
        if (out.domain.workbench_region_changed
            || out.status_changed
            || out.domain.uninstalled_changed)
            && let Some(exit) = self.reconcile_custom_workbench()
        {
            self.pending_workbench_exit = Some(exit);
        }
        if (out.domain.modal_changed && self.plugins.window().active_modal().is_some())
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

    /// Requests on-demand activation of a `Dormant` enabled plugin for this window.
    pub fn activate_plugin(&mut self, plugin_id: &str) -> Result<(), ErrorCode> {
        if self.plugins.window().has_dynamic_components(plugin_id) {
            return self.plugins.set_component_native(plugin_id, true);
        }
        self.activate_window_plugin(plugin_id)
    }

    pub(super) fn activate_window_plugin(&mut self, plugin_id: &str) -> Result<(), ErrorCode> {
        // A dormant plugin can wake between a settings change and the next broadcast.
        self.sync_plugin_context_meta();
        self.plugins
            .activate_plugin(plugin_id, self.playback.session(), self.catalog.store())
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

    pub fn announce_plugin_media_if_loaded(&mut self, now: Instant) -> PluginBatchOutcome {
        // The plugin generation advances before prepare. A late Loaded for
        // the old entry must not consume the new entry's one MediaOpened.
        if self.has_media_load_pending() {
            return PluginBatchOutcome::default();
        }
        self.run_plugin_outcome(|ctrl, ctx| ctrl.announce_media_if_loaded(ctx, now))
    }

    pub fn reconcile_plugin_enhancements(&mut self, now: Instant) -> PluginBatchOutcome {
        self.run_plugin_outcome(|ctrl, mut ctx| ctrl.reconcile_enhancements(&mut ctx, now))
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
        self.run_plugin_outcome(|ctrl, mut ctx| ctrl.step_timed_overlay_frame(&mut ctx, now))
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
                // Activation can hand the same request to a freshly woken
                // resolver. Keep its exact row even if that row was removed.
                let uri = self.plugins.pending_manual_queue_uri();
                if uri.is_none() || self.catalog.preparing_manual_queue() != uri.as_ref() {
                    self.catalog.prepare_native_queue_item(uri.as_ref(), true);
                }
                self.catalog.cancel_remote_load();
                let generation = self.playback.begin_plugin_resolve();
                let np = self.playback.poll_now_playing(true, now);
                (Some(generation), np)
            }
            PluginSideEffect::MediaLoadCancelled => {
                self.catalog.clear_native_preparation();
                let _ = self.playback.cancel_in_flight_load(true);
                (None, None)
            }
            PluginSideEffect::MediaOpenSucceeded => {
                self.catalog.cancel_remote_load();
                self.playback.commit_media_open_generation();
                self.prepare_opened_media(None);
                (None, None)
            }
            PluginSideEffect::MediaOpenFailed { .. } => {
                self.catalog.clear_native_preparation();
                self.catalog.cancel_remote_load();
                self.playback.commit_media_open_generation();
                let np = self.playback.on_media_open_failed(now);
                (None, np)
            }
            PluginSideEffect::PlaybackStopped => {
                self.catalog.clear_native_open();
                self.queue_pause_after_each = false;
                self.playback.on_media_stopped();
                self.plugins
                    .replace_subtitle_track_revisions(std::iter::empty());
                self.rebuild_directory_rows();
                if let Some(wb) = self.custom_workbench.as_mut() {
                    wb.cancel_interactions(DialCancelReason::MediaChanged);
                }
                (None, None)
            }
            _ => (None, None),
        }
    }

    /// Refresh the source in every page that owns it, preserving the user's
    /// active tab. Retire in-flight replies before issuing the new generations.
    pub fn refresh_workbench_source(
        &mut self,
        plugin: &str,
        source: &str,
        now: Instant,
    ) -> PluginBatchOutcome {
        let ids: Vec<_> = self
            .plugins
            .catalog_visits
            .ordered_visits()
            .into_iter()
            .filter(|v| v.plugin_id == plugin && v.source_id == source)
            .map(|v| v.visit_id)
            .collect();
        let mut out = PluginBatchOutcome::default();
        for id in ids {
            if self.plugins.catalog_visits.retry_visit(id) {
                out.merge(self.plugins.browse_visit(id, None, now));
            }
        }
        self.reconcile_plugin_outcome(&mut out);
        out
    }

    /// The active media supplies the target. Only a confirmed selection in
    /// this source can distinguish two directory rows playing that target.
    pub fn playing_visit_entry_index(&self, visit: &crate::CatalogVisit) -> Option<usize> {
        use iris_core::media_uri::MediaUri;

        let meta = self.plugins.active_stream_meta()?;
        if !meta.matches_source(Some(&visit.plugin_id), Some(&visit.source_id)) {
            return None;
        }
        let target = meta.entry_id.as_deref()?;
        let row = match self.catalog.confirmed_source_row() {
            Some((
                MediaUri::Plugin {
                    plugin_id,
                    source_id,
                    entry_id,
                },
                MediaUri::Plugin { entry_id: row, .. },
            )) if *plugin_id == visit.plugin_id
                && *source_id == visit.source_id
                && entry_id == target =>
            {
                Some(row.as_str())
            }
            _ => None,
        };
        visit.playing_index(target, row)
    }

    /// Validate and deduplicate before preempting another media load.
    pub fn resolve_visit_entry(
        &mut self,
        target: &crate::plugins::CatalogEntryTarget,
        start: Option<iris_api::v2::source::PlaybackStart>,
        now: Instant,
    ) -> Option<PluginBatchOutcome> {
        let key = &target.key;
        let v = self.plugins.catalog_visits.visit(target.visit_id)?;
        if v.page_generation() != target.page_generation
            || !v.can_use_entries()
            || self.plugins.resolving_visit_entry(target, start)
        {
            return None;
        }
        let row = v.find_entry(key).filter(|r| r.entry.is_playable())?;
        let pid = v.plugin_id.clone();
        if !self
            .plugins
            .plugin_identity(&pid)
            .is_some_and(|(installation, _)| installation == key.provider_installation_id)
        {
            return None;
        }
        let folder = v.folder_id.clone();
        let item = v.playlist_entry(row);
        let entry_id = item.entry_id.clone();
        let title = Some(item.title.clone());
        let intent = crate::plugins::ResolveIntent {
            start,
            entry_variants: item.variants,
            origin: crate::plugins::PlaybackOrigin::Selection {
                visit: Some(Box::new(target.clone())),
                row: key.distinct_row(&pid),
                details: item.details.map(Box::new),
            },
            ..Default::default()
        };
        self.cancel_in_flight_media_loads();
        Some(self.run_plugin_outcome(|ctrl, mut ctx| {
            ctrl.resolve_in_folder_with_intent(
                &mut ctx,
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
        }))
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

    pub(super) fn finish_cancelled_opening_group(&mut self) {
        self.catalog.clear_native_open();
        self.playback.on_media_stopped();
        self.plugins
            .replace_subtitle_track_revisions(std::iter::empty());
        self.rebuild_directory_rows();
    }

    pub fn cancel_playback_group(&mut self) -> bool {
        let was_resolving = self.plugins.has_pending_media_load();
        let (cancelled, stopped_opening) = self
            .plugins
            .cancel_playback_group_with_player(self.playback.session_mut());
        if stopped_opening {
            self.finish_cancelled_opening_group();
        } else if cancelled && was_resolving && !self.plugins.has_pending_media_load() {
            let _ = self.playback.cancel_in_flight_load(true);
        }
        cancelled
    }

    pub fn begin_playback_group(
        &mut self,
        visit: u64,
        key: &crate::plugins::CatalogEntryKey,
        start: Option<iris_api::v2::source::PlaybackStart>,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.cancel_playback_group();
        let mut out =
            self.plugins
                .begin_playback_group(self.playback.session_mut(), visit, key, start, now);
        self.reconcile_plugin_outcome(&mut out);
        out
    }

    pub fn resolve_plugin_uri(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        entry_id: &str,
        title: Option<String>,
        intent: MediaOpenIntent,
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
        let manual_queue = intent == MediaOpenIntent::ManualQueue;
        if intent == MediaOpenIntent::ReturnSource
            || (!manual_queue && !self.catalog.is_queue_active(Some(&uri)))
        {
            return self.open_plugin_item(params, None, None, now);
        }
        let (intent, folder) = self
            .catalog
            .queue_intent(&self.plugins, &uri, None, manual_queue);
        self.run_plugin_outcome(|ctrl, mut ctx| {
            ctrl.resolve_in_folder_with_intent(&mut ctx, params, folder, intent, now)
        })
    }

    pub fn switchable_stream(&self) -> Option<&crate::plugins::ActiveStreamMeta> {
        if self.has_media_load_pending() {
            return None;
        }
        self.plugins.switchable_stream(self.playback.session())
    }

    pub fn switch_stream_variant(
        &mut self,
        variant_id: &str,
        now: Instant,
    ) -> Option<PluginBatchOutcome> {
        if self.has_media_load_pending() {
            return None;
        }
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

    pub fn panel_action(
        &mut self,
        mount: iris_api::v2::Id,
        revision: iris_api::v2::WireU64,
        action: String,
        value: Option<String>,
        editor: Option<iris_api::EditorTarget>,
    ) -> Result<(), ErrorCode> {
        self.with_plugin_ctx(|ctrl, ctx| {
            if ctrl.is_safe_mode() {
                return Err(ErrorCode::Denied);
            }
            let snapshot = ctrl.playback_snapshot(ctx.player, ctx.store);
            ctrl.window()
                .panel_action(mount, revision, action, value, editor, Some(snapshot))
        })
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
        let mut out = self.plugins.install_plugin_from_github(raw_spec)?;
        self.reconcile_plugin_outcome(&mut out);
        Ok(out)
    }

    pub(crate) fn install_private_plugin(
        &mut self,
        plugin: iris_plugin_host::PrivatePlugin,
        token: String,
        session_cancel: iris_base::rt::CancelToken,
    ) -> Result<PluginBatchOutcome, String> {
        let mut out = self.plugins.start_github_install(
            iris_plugin_host::GithubInstall::Private {
                plugin,
                token,
                session_cancel,
            },
            None,
        )?;
        self.reconcile_plugin_outcome(&mut out);
        Ok(out)
    }

    pub fn refresh_plugin_directory(&mut self) -> bool {
        iris_plugin_host::PluginRegistry::set_error_locale(self.active_locale);
        self.plugins.refresh_plugin_directory()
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
        self.run_plugin_outcome(|ctrl, mut ctx| {
            ctrl.drain_shared_github_updater_events(&mut ctx, active_plugins_elsewhere)
        })
    }

    pub fn poll_window_github_updates(
        &mut self,
        active_plugins_elsewhere: &BTreeSet<String>,
    ) -> PluginBatchOutcome {
        let mut out = self
            .plugins
            .poll_window_github_updates(self.playback.session(), active_plugins_elsewhere);
        self.reconcile_plugin_outcome(&mut out);
        out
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

    // A local disable can precede the catalog update. An uninstall keeps
    // the preference intact until the host confirms removal.
    pub(super) fn wants_plugin_enabled(&self, id: &str) -> bool {
        !self.settings().disabled_plugins.iter().any(|d| d == id)
    }

    pub fn reload_plugins(&mut self, now: Instant) -> (Vec<String>, PluginBatchOutcome) {
        let (ids, mut out) = self.with_plugin_ctx(|ctrl, ctx| {
            let disabled = &ctx.settings.disabled_plugins;
            ctrl.reload_plugins(ctx, disabled, now)
        });
        self.reconcile_plugin_outcome(&mut out);
        (ids, out)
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
            && self.playback.failed_photo_uri().is_none()
            && PluginController::annotation_selection_uri(player, self.settings()).is_some()
    }

    /// A shared profile snapshot can contain markers for a private photo.
    /// The inspector, command palette and clipboard must agree on visibility.
    pub fn visible_annotation_uri(&self) -> Option<iris_core::media_uri::MediaUri> {
        let player = self.playback.session();
        let visible = if player.kind() == Some(Kind::Photo) {
            !self.has_media_load_pending() && self.can_access_photo_annotations()
        } else {
            player.may_share_current_identity()
        };
        visible.then(|| player.current_media_uri()).flatten()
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
