//! Workbench instance lifecycle, subtitle track revision replacement, media/seek
//! generation fencing, source reconciliation, and overlay/enhancement lifetime
//! reconciliation on [`super::PluginController`].

use std::collections::BTreeMap;
use std::time::Instant;

use iris_api::DecorNode;
use iris_api::v2::{Capability, ErrorCode, Id, enhance::Chapter as ApiChapter};
use iris_plugin_host::{BeginSubtitleTranslationParams, SubtitleTransferGrant};

use super::PluginController;
use super::enhance::step_overlay_frame_inner;
use super::lifecycle::PendingIntentKind;
use super::ports::{PluginBatchOutcome, PluginContext, PluginSideEffect, SessionPort};
use super::sources::{ActiveSource, SourceHealth};

impl PluginController {
    /// Allocates and registers a live custom workbench instance identifier on this window.
    pub fn open_workbench_instance(&mut self) -> Result<Id, ErrorCode> {
        if self.safe_mode {
            return Err(ErrorCode::Denied);
        }
        let id = self.window.open_workbench_instance()?;
        self.alive_workbench_ids.insert(id);
        Ok(id)
    }

    /// Closes a custom workbench instance, revoking subtitle translation grants and dropping
    /// pending workbench-scoped intents.
    pub fn close_workbench_instance(&mut self, workbench_instance_id: Id) {
        self.alive_workbench_ids.remove(&workbench_instance_id);
        self.cancel_pending_intents_for_workbench(workbench_instance_id);
        self.window.close_workbench_instance(workbench_instance_id);
    }

    /// Returns the tracked content revision for subtitle `track_id`, if currently active.
    pub fn subtitle_track_revision(&self, track_id: i64) -> Option<u64> {
        self.subtitle_track_revisions.get(&track_id).copied()
    }

    /// Updates a single subtitle track revision on `WindowSession`, revoking any grants
    /// or pending subtitle translation intents bound to older revisions of `track_id`.
    pub fn set_subtitle_track_revision(&mut self, track_id: i64, revision: u64) {
        self.subtitle_track_revisions.insert(track_id, revision);
        self.drop_stale_subtitle_translation_intents(track_id, revision);
        if !self.safe_mode {
            self.window.set_subtitle_track_revision(track_id, revision);
        }
    }

    /// Replaces the full active subtitle track revision map, clearing stale/removed track IDs,
    /// pruning queued subtitle translation intents for removed or updated tracks, and revoking
    /// grants for removed tracks on `WindowSession`.
    pub fn replace_subtitle_track_revisions(
        &mut self,
        revisions: impl IntoIterator<Item = (i64, u64)>,
    ) {
        let next: BTreeMap<i64, u64> = revisions.into_iter().collect();
        let removed: Vec<i64> = self
            .subtitle_track_revisions
            .keys()
            .copied()
            .filter(|id| !next.contains_key(id))
            .collect();
        self.subtitle_track_revisions = next;
        self.drop_stale_subtitle_translation_intents_against_map();
        if !self.safe_mode {
            // Revoke active grants for removed tracks (0 never matches any live revision >= 1)
            // before propagating surviving tracks so `active_subtitle_track_id` stays valid.
            for track_id in removed {
                self.window.set_subtitle_track_revision(track_id, 0);
            }
            for (&track_id, &revision) in &self.subtitle_track_revisions {
                self.window.set_subtitle_track_revision(track_id, revision);
            }
        }
    }

    /// Explicitly revokes an active subtitle translation grant.
    pub fn revoke_subtitle_translation(&self, grant_id: Id) -> bool {
        if self.safe_mode {
            return false;
        }
        self.window.revoke_subtitle_translation(grant_id)
    }

    /// Starts a scoped, single-use subtitle translation request immediately on `WindowSession`.
    pub fn begin_subtitle_translation(
        &mut self,
        params: BeginSubtitleTranslationParams,
    ) -> Result<SubtitleTransferGrant, ErrorCode> {
        if self.safe_mode {
            return Err(ErrorCode::Denied);
        }
        self.window.begin_subtitle_translation(params)
    }

    /// Requests a declarative workbench region update (`DecorNode`s). If the plugin is `Dormant`
    /// or `Loading`, activates it on demand and enqueues a [`super::ScopedPendingIntent`] that revalidates
    /// digest/generation/capability before delivering at most once upon `Ready`.
    pub fn request_workbench_region(
        &mut self,
        plugin_id: &str,
        region_id: &str,
        canvas_size: [f32; 2],
        duration_secs: f64,
        chapters: &[ApiChapter],
        now: Instant,
    ) -> Result<(), ErrorCode> {
        if self.safe_mode {
            return Err(ErrorCode::Denied);
        }
        if !iris_api::is_valid_id(plugin_id)
            || !iris_api::is_valid_id(region_id)
            || !canvas_size[0].is_finite()
            || !canvas_size[1].is_finite()
            || canvas_size[0] <= 0.0
            || canvas_size[1] <= 0.0
            || !duration_secs.is_finite()
            || duration_secs < 0.0
        {
            return Err(ErrorCode::InvalidArgument);
        }
        let Some(info) = self.window.list().iter().find(|p| p.id == plugin_id) else {
            return Err(ErrorCode::StaleHandle);
        };
        if !info.enabled {
            return Err(ErrorCode::StaleHandle);
        }
        if !chapters.is_empty() && !info.has_capability(Capability::ReadChapters) {
            return Err(ErrorCode::Denied);
        }
        let has_region = info
            .workbench
            .as_ref()
            .is_some_and(|bundle| bundle.has_region(region_id));
        if !has_region {
            return Err(ErrorCode::InvalidArgument);
        }
        // Pure declarative workbenches without Wasm code do not handle region requests.
        let has_wasm = info
            .manifest
            .as_deref()
            .is_some_and(|manifest| manifest.entry.is_some());
        if !has_wasm {
            return Ok(());
        }
        if self.window.is_ready(plugin_id) {
            return self.window.request_workbench_region(
                plugin_id,
                region_id,
                canvas_size,
                duration_secs,
                chapters,
            );
        }
        match info.status {
            iris_plugin_host::PluginStatus::Dormant
            | iris_plugin_host::PluginStatus::Loading
            | iris_plugin_host::PluginStatus::Ready => {
                self.enqueue_pending_intent_for_plugin(
                    plugin_id,
                    PendingIntentKind::WorkbenchRegion {
                        region_id: region_id.to_owned(),
                        canvas_size,
                        duration_secs,
                        chapters: chapters.to_vec(),
                    },
                    now,
                )?;
                Ok(())
            }
            iris_plugin_host::PluginStatus::FaultSuspended => Err(ErrorCode::Denied),
            iris_plugin_host::PluginStatus::Failed(code) => Err(code),
            _ => Err(ErrorCode::StaleHandle),
        }
    }

    /// Returns the currently active decorative nodes for `(plugin_id, region_id)`.
    pub fn workbench_region_nodes(&self, plugin_id: &str, region_id: &str) -> &[DecorNode] {
        if self.safe_mode {
            return &[];
        }
        self.window.workbench_region_nodes(plugin_id, region_id)
    }

    /// Advances the seek generation on `WindowSession` without advancing media generation
    /// (preserving active full-track subtitle translation grants across ordinary seeks).
    pub fn notify_seek_advanced(&mut self) {
        if !self.safe_mode {
            let _ = self.window.advance_seek();
        }
    }

    /// Synchronizes plugin stream ownership after a non-plugin or plugin media open finishes.
    pub fn sync_media_open_state<P: SessionPort>(&mut self, player: &P) {
        self.stream.scoped_released = false;
        if !player.has_scoped_stream() {
            self.window.clear_active_stream();
            self.stream.stream_plugin = None;
            self.stream.active_stream_meta = None;
            self.stream.clear_playlist();
            self.stream.clear_resolved_timeline();
        }
    }

    pub fn close_browse(&mut self, active_source: &mut ActiveSource) -> PluginBatchOutcome {
        self.cancel_pending_browse_intents(None, None);
        self.browse.close_view(&self.window, active_source)
    }

    /// Cancels any in-flight plugin `resolve` request without disturbing directory browsing.
    pub fn cancel_resolve_load(&mut self) -> bool {
        let cancelled_intent = self.cancel_pending_resolve_intents(None, None);
        let Some(pending) = self.browse.cancel_resolve() else {
            return cancelled_intent;
        };
        let _ = self
            .window
            .cancel_request(&pending.plugin_id, pending.req_id);
        true
    }

    pub fn cancel_requests_for(
        &mut self,
        active_source: &mut ActiveSource,
        pid: Option<&str>,
        sid: Option<&str>,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        let had_pending_browse_intent = self.cancel_pending_browse_intents(pid, sid);
        if had_pending_browse_intent
            || self.browse.has_browse_for(pid, sid)
            || matches!(
                active_source,
                ActiveSource::Plugin(view)
                    if pid.is_none_or(|id| id == view.plugin_id)
                        && sid.is_none_or(|id| id == view.source_id)
            )
        {
            out.merge(self.close_browse(active_source));
        }
        let had_resolve_intent = self.cancel_pending_resolve_intents(pid, sid);
        if had_resolve_intent
            || (self.browse.has_media_load_for(pid, sid) && self.cancel_resolve_load())
        {
            out.effects.push(PluginSideEffect::MediaLoadCancelled);
        }
        out
    }

    pub fn source_health(&self, plugin_id: &str, source_id: &str) -> Option<SourceHealth> {
        self.browse.source_health(plugin_id, source_id)
    }

    pub fn reconcile_active_source(
        &mut self,
        active_source: &mut ActiveSource,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        // Prune cached last-seen listings / health for sources that no longer exist.
        let live_sources: Vec<(String, String, String, String, bool, Option<String>)> = self
            .window
            .media_sources()
            .into_iter()
            .map(|(pid, pname, src)| {
                (
                    pid.to_owned(),
                    pname.to_owned(),
                    src.id.clone(),
                    src.name.clone(),
                    src.supports_search,
                    src.auth_command_id.clone(),
                )
            })
            .collect();
        let live_summaries: Vec<(String, String)> = self
            .source_summaries()
            .into_iter()
            .flat_map(|(pid, _, entries)| {
                entries
                    .iter()
                    .map(move |entry| (pid.to_owned(), entry.entry_id.clone()))
            })
            .collect();
        self.browse.retain_live_sources(|pid, sid| {
            live_sources
                .iter()
                .any(|(live_pid, _, live_sid, _, _, _)| live_pid == pid && live_sid == sid)
                || live_summaries
                    .iter()
                    .any(|(sum_pid, sum_sid)| sum_pid == pid && sum_sid == sid)
        });
        let ActiveSource::Plugin(ps) = active_source else {
            return out;
        };
        if let Some((_, fresh_pname, _, fresh_name, fresh_search, fresh_auth)) = live_sources
            .iter()
            .find(|(pid, _, sid, _, _, _)| pid == &ps.plugin_id && sid == &ps.source_id)
        {
            let mut updated = false;
            if ps.plugin_name != *fresh_pname {
                ps.plugin_name = fresh_pname.clone();
                updated = true;
            }
            if ps.source_name != *fresh_name {
                if ps.folder_id.is_none() || ps.folder_id.as_deref() == Some("/") {
                    ps.title = fresh_name.clone();
                }
                ps.source_name = fresh_name.clone();
                updated = true;
            }
            if ps.supports_search != *fresh_search {
                ps.supports_search = *fresh_search;
                updated = true;
            }
            if ps.auth_command_id != *fresh_auth {
                ps.auth_command_id = fresh_auth.clone();
                updated = true;
            }
            if updated {
                out.domain.catalog_changed = true;
            }
        } else if self.has_pending_browse_intent_for(&ps.plugin_id, &ps.source_id)
            || live_summaries
                .iter()
                .any(|(pid, sid)| pid == &ps.plugin_id && sid == &ps.source_id)
        {
            // Keep the loading placeholder while a Dormant source plugin wakes up.
        } else {
            let (pid, sid) = (ps.plugin_id.clone(), ps.source_id.clone());
            self.browse.evict_last_seen(Some(&pid), Some(&sid));
            out.merge(self.cancel_requests_for(active_source, Some(&pid), Some(&sid)));
            *active_source = ActiveSource::Local;
            out.domain.catalog_changed = true;
        }
        out
    }

    /// Advances the media generation, releasing any active `ScopedStream` and resetting
    /// timed overlays while preserving context-scoped `Origin` consent prompts.
    pub fn advance_media<P: SessionPort>(&mut self, player: &mut P) -> (bool, PluginBatchOutcome) {
        self.annotations.media_changed();
        self.clear_last_state_snapshot();
        self.subtitle_track_revisions.clear();
        let mut out = PluginBatchOutcome::default();
        let had_scoped = player.has_scoped_stream();
        if had_scoped {
            player.release_scoped();
        }
        match self.window.advance_media() {
            Ok(()) => {
                self.drop_stale_pending_intents_on_media_change();
                if had_scoped {
                    self.stream.scoped_released = true;
                    out.domain.playback_changed = true;
                }
                self.stream.stream_plugin = None;
                if self.stream.active_stream_meta.take().is_some() {
                    out.domain.stream_meta_cleared = true;
                }
                self.stream.clear_playlist();
                self.stream.clear_resolved_timeline();
                out.merge(self.reset_timed_overlays());
                (true, out)
            }
            Err(error) => {
                if had_scoped {
                    self.stream.scoped_released = true;
                    out.domain.playback_changed = true;
                    if self.stream.active_stream_meta.take().is_some() {
                        out.domain.stream_meta_cleared = true;
                    }
                }
                log::warn!("advance_plugin_media failed: {error:?}");
                let prefix = self
                    .locale
                    .pick("媒体切换暂未完成", "Media switch incomplete");
                out.push_toast(
                    format!(
                        "{prefix} · {}",
                        crate::i18n::error_code_label(self.locale, error)
                    ),
                    true,
                );
                (false, out)
            }
        }
    }

    pub fn reset_timed_overlays(&mut self) -> PluginBatchOutcome {
        self.window.reset_timed_overlays();
        let had = self.overlay_frame.take().is_some();
        let mut out = PluginBatchOutcome::default();
        if had {
            out.domain.overlay_changed = true;
        }
        out.effects.push(PluginSideEffect::ClearAllGlyphs);
        out.effects.push(PluginSideEffect::ClearOverlayWake);
        out
    }

    pub fn sync_overlay_clock<P: SessionPort>(
        &mut self,
        player: &P,
        now: Instant,
    ) -> PluginBatchOutcome {
        let st = player.state();
        self.window.update_overlay_clock(
            st.time_pos,
            st.speed,
            st.paused || st.ended || !st.loaded,
            st.buffering,
            st.duration,
            now,
        );
        let mut out = PluginBatchOutcome::default();
        out.effects.push(PluginSideEffect::ClearOverlayWake);
        out
    }

    pub fn advance_seek<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        self.notify_seek_advanced();
        if self.overlay_frame.take().is_some() {
            out.domain.overlay_changed = true;
        }
        out.effects.push(PluginSideEffect::ClearAllGlyphs);
        out.effects.push(PluginSideEffect::ClearOverlayWake);
        if let Some(report) = self.window.advance_overlay_seek() {
            out.merge(self.apply_poll_report_ref(&mut ctx, report, now));
        }
        out
    }

    pub fn reconcile_enhancements<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.reconcile_enhancements_ref(&mut ctx, now)
    }

    pub(super) fn reconcile_enhancements_ref<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let (media_loaded, position_ms) = {
            let st = ctx.player.state();
            (st.loaded, (st.time_pos.max(0.) * 1000.) as u64)
        };
        let (revoked, reports) = self
            .window
            .reconcile_enhancements(media_loaded, position_ms, now);
        let mut out = PluginBatchOutcome::default();
        let revoked_any = !revoked.revoked_owners.is_empty();
        for owner in revoked.revoked_owners {
            ctx.player.revoke_plugin_tracks(&owner);
            out.effects.push(PluginSideEffect::ClearOwnerGlyphs(owner));
        }
        if revoked.clear_timeline {
            ctx.player.flush_deferred();
            out.domain.timeline_changed = true;
        }
        if revoked.clear_lut {
            let _ = ctx.player.set_monitor_lut(None);
            out.domain.lut_changed = true;
        }
        for report in reports {
            out.merge(self.apply_poll_report_ref(ctx, report, now));
        }
        if revoked_any {
            out.domain.playback_changed = true;
            out.domain.overlay_changed = true;
            out.merge(self.step_timed_overlay_frame_ref(ctx, now));
        }
        out
    }

    pub fn update_overlay_window<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let media_loaded = ctx.player.state().loaded;
        let mut out = PluginBatchOutcome::default();
        for report in self.window.update_overlay_window(media_loaded, now) {
            out.merge(self.apply_poll_report_ref(&mut ctx, report, now));
        }
        out
    }

    pub fn step_timed_overlay_frame<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.step_timed_overlay_frame_ref(&mut ctx, now)
    }

    pub(super) fn step_timed_overlay_frame_ref<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let media_loaded = ctx.player.state().loaded;
        let (reports, mut out) =
            step_overlay_frame_inner(&mut self.window, media_loaded, &mut self.overlay_frame, now);
        for report in reports {
            out.merge(self.apply_poll_report_ref(ctx, report, now));
        }
        out
    }

    pub fn reconcile_lifetimes<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = self.reconcile_lifetimes_ref(&mut ctx, now);
        out.merge(self.drain_pending_intents_ref(&mut ctx, now));
        out
    }

    pub(super) fn reconcile_lifetimes_ref<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = self.reconcile_enhancements_ref(ctx, now);
        if self.stream.reconcile_live(&self.window) {
            out.domain.stream_meta_cleared = true;
        }
        if self
            .browse
            .page_binding
            .as_ref()
            .is_some_and(|b| !b.is_live())
        {
            out.merge(self.close_browse(ctx.active_source));
            *ctx.active_source = ActiveSource::Local;
            out.domain.catalog_changed = true;
        }
        let has_modal = self.window.active_modal().is_some();
        let current_gen = self.window.generation();
        out.merge(self.consent.reconcile(
            &self.window,
            current_gen,
            has_modal,
            &mut self.modal,
            now,
        ));
        if self.owns_github_updater {
            out.merge(self.flush_idle_github_updates_ref(ctx.player, None));
        }
        out
    }
}
