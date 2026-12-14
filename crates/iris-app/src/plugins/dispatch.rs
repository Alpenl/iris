//! Bounded `WindowSession::poll` draining, action/effect execution, and notice
//! routing for [`super::PluginController`].

use std::borrow::Cow;
use std::path::Path;
use std::time::Instant;

use iris_api::v2::{
    AutoRuleStateKey, ErrorCode, HostEvent, Id, QueueOrder as ApiQueueOrder,
    SidebarTab as ApiSidebarTab,
    source::{PlaybackSnapshot, PlaylistEntry, SourceDescriptor},
};
use iris_api::{MediaKind, SourceEntryKind};
use iris_core::catalog::{QueueItem, QueueOrder, SidebarMode};
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::ownership::{
    AutomationOutcome, AutomationOwner, ControlledStateKey, SessionOwnership,
};
use iris_core::player::TrackKind;
use iris_core::store::Store;
use iris_plugin_host::{
    ActionKind, Event as PluginEvent, Notice, PollReport, RequestTarget, SourceError, WindowAction,
};

use super::enhance::{EnhancementStep, apply_ready_effect_step, execute_enhancement_step};
use super::ports::{PluginBatchOutcome, PluginContext, PluginSideEffect, SessionPort};
use super::sources::{
    ActiveSource, ActiveStreamMeta, StreamReply, prefer_fresh_stream_variants,
    resolve_playlist_current, save_player_progress_sync, should_fallback_error_toast,
};
use super::{
    PluginController, QueueEventDigest, WorkspaceEventDigest, WorkspaceSnapshotMeta,
    aspect_wire_name, queue_order_wire_name, sidebar_wire_name,
};

impl PluginController {
    /// Drains bounded `WindowSession` events, reconciles lifetimes, applies actions/effects/notices
    /// in deterministic order, and dispatches ready deferred commands.
    pub fn poll<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let report = self.window.poll();
        self.bind_current_file(ctx.player);
        let mut out = self.reconcile_lifetimes_ref(&mut ctx, now);
        if self.owns_github_updater {
            out.merge(self.drain_github_updater_events_ref(&mut ctx, None));
        }
        out.merge(self.apply_poll_report_ref(&mut ctx, report, now));
        out.merge(self.drain_pending_intents_ref(&mut ctx, now));
        out
    }

    pub fn broadcast<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        event: PluginEvent,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.bind_current_file(ctx.player);
        let report = self.window.broadcast(&event);
        self.apply_poll_report_ref(&mut ctx, report, now)
    }

    pub fn announce_media_if_loaded<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        if !ctx.player.state().loaded {
            return PluginBatchOutcome::default();
        }
        self.bind_current_file(ctx.player);
        let cur_uri = ctx.player.current_media_uri();
        let snap = self.playback_snapshot(ctx.player, ctx.store);
        let Some(report) = self.window.announce_media_opened(snap.clone()) else {
            return PluginBatchOutcome::default();
        };
        self.last_state_media_uri = cur_uri;
        self.last_state_snapshot = Some(snap);
        self.apply_poll_report_ref(&mut ctx, report, now)
    }

    /// Emits `HostEvent::Tick` at most at 5Hz (`200ms`) when state-listening plugins are active.
    pub fn maybe_tick<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        if !self.is_tick_due(now) {
            return PluginBatchOutcome::default();
        }
        self.last_tick = now;
        let st = ctx.player.state();
        let ev = HostEvent::Tick {
            generation: self.window.generation(),
            position: st.time_pos,
            duration: st.duration,
            paused: st.paused,
        };
        self.bind_current_file(ctx.player);
        let report = self.window.broadcast(&ev);
        self.apply_poll_report_ref(&mut ctx, report, now)
    }

    /// Broadcasts `HostEvent::StateChanged` whenever any non-position field of the full
    /// [`PlaybackSnapshot`] changed since the last broadcast (eliminating `StateChanged`
    /// starvation while avoiding 5Hz position jitter spam).
    pub fn broadcast_state_changed<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        if let Some(prev) = self.last_state_snapshot.as_ref()
            && snapshot_matches_live_state(
                prev,
                self.last_state_media_uri.as_ref(),
                ctx.player,
                ctx.store,
                self.window.generation().media,
                &self.workspace_meta,
            )
        {
            return PluginBatchOutcome::default();
        }
        let cur_uri = ctx.player.current_media_uri();
        let snap = self.playback_snapshot(ctx.player, ctx.store);
        if self
            .last_state_snapshot
            .as_ref()
            .is_some_and(|prev| !state_changed_meaningfully(prev, &snap))
        {
            self.last_state_media_uri = cur_uri;
            return PluginBatchOutcome::default();
        }
        self.last_state_media_uri = cur_uri;
        self.last_state_snapshot = Some(snap.clone());
        let ev = HostEvent::StateChanged {
            generation: self.window.generation(),
            snapshot: snap,
        };
        self.bind_current_file(ctx.player);
        let report = self.window.broadcast(&ev);
        self.apply_poll_report_ref(&mut ctx, report, now)
    }

    pub fn broadcast_media_closed<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.clear_last_state_snapshot();
        let ev = HostEvent::MediaClosed {
            generation: self.window.generation(),
        };
        let report = self.window.broadcast(&ev);
        self.apply_poll_report_ref(&mut ctx, report, now)
    }

    pub fn broadcast_media_ended<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let ev = HostEvent::MediaEnded {
            generation: self.window.generation(),
        };
        let report = self.window.broadcast(&ev);
        self.apply_poll_report_ref(&mut ctx, report, now)
    }

    pub fn broadcast_seeked<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        position: f64,
        now: Instant,
    ) -> PluginBatchOutcome {
        let ev = HostEvent::Seeked {
            generation: self.window.generation(),
            position,
        };
        let report = self.window.broadcast(&ev);
        self.apply_poll_report_ref(&mut ctx, report, now)
    }

    pub fn broadcast_workspace_changed<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        if !self.is_workspace_event_dirty() {
            return PluginBatchOutcome::default();
        }
        let digest = WorkspaceEventDigest {
            locale: self.workspace_meta.locale.clone(),
            theme_mode: self.workspace_meta.theme_mode.clone(),
            active_theme_id: self.workspace_meta.active_theme_id.clone(),
            fullscreen: self.workspace_meta.fullscreen,
            always_on_top: self.workspace_meta.always_on_top,
            sidebar_open: self.workspace_meta.sidebar_open,
            sidebar_mode: self.workspace_meta.sidebar_mode,
        };
        self.last_workspace_event = Some(digest.clone());
        let ev = HostEvent::WorkspaceChanged {
            locale: digest.locale,
            theme_mode: digest.theme_mode,
            active_theme_id: digest.active_theme_id,
            fullscreen: digest.fullscreen,
            always_on_top: digest.always_on_top,
            sidebar_open: digest.sidebar_open,
            sidebar_mode: map_sidebar_mode_to_api(digest.sidebar_mode),
        };
        let report = self.window.broadcast(&ev);
        self.apply_poll_report_ref(&mut ctx, report, now)
    }

    pub fn broadcast_queue_changed<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let digest = QueueEventDigest {
            len: self.workspace_meta.queue_len,
            current_index: self.workspace_meta.queue_index,
            order: self.workspace_meta.queue_order,
        };
        if self.last_queue_event == Some(digest) {
            return PluginBatchOutcome::default();
        }
        self.last_queue_event = Some(digest);
        let ev = HostEvent::QueueChanged {
            len: digest.len,
            current_index: digest.current_index,
            order: map_queue_order_to_api(digest.order),
        };
        let report = self.window.broadcast(&ev);
        self.apply_poll_report_ref(&mut ctx, report, now)
    }

    pub fn apply_poll_report<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        report: PollReport,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.apply_poll_report_ref(&mut ctx, report, now)
    }

    pub(super) fn apply_poll_report_ref<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        report: PollReport,
        now: Instant,
    ) -> PluginBatchOutcome {
        let PollReport {
            actions,
            effects,
            notices,
            dirty,
            active_modal_replied,
            status_changed,
        } = report;
        let mut out = PluginBatchOutcome {
            dirty_slots: dirty,
            status_changed,
            ..Default::default()
        };
        if status_changed {
            out.domain.locations_reloaded = true;
            self.refresh_window_slot_cache();
        } else {
            if dirty.theme {
                self.refresh_theme_summary();
            }
        }
        for action in actions {
            if action.is_live(self.window.generation()) {
                out.merge(self.execute_window_action_ref(ctx, action, now));
            }
        }
        for effect in effects {
            let (nested, eff_out) = apply_ready_effect_step(
                &mut self.window,
                ctx.player,
                ctx.store,
                &mut self.overlay_frame,
                effect,
                now,
                self.locale,
            );
            out.merge(eff_out);
            for rep in nested {
                out.merge(self.apply_poll_report_ref(ctx, rep, now));
            }
        }
        for notice in notices {
            out.merge(self.apply_notice_ref(ctx, notice, now));
        }
        if dirty.theme {
            out.domain.theme_changed = true;
        }
        if dirty.preset {
            out.domain.presets_changed = true;
        }
        if dirty.workbench_region {
            out.domain.workbench_region_changed = true;
        }
        if dirty.sources {
            out.merge(self.reconcile_active_source(ctx.active_source));
            if !ctx.active_source.is_local() {
                out.domain.catalog_changed = true;
            }
        }
        if dirty.modal
            || (active_modal_replied
                && self
                    .window
                    .active_modal()
                    .is_some_and(|(pid, modal)| self.modal.is_submitting(pid, &modal.id)))
        {
            self.modal.on_presentation(self.window.active_modal());
            out.domain.modal_changed = true;
        }
        out
    }

    fn resolve_plugin_rule_id(&self, plugin_id: &str, key: ControlledStateKey) -> String {
        let api_key = map_controlled_state_key_to_api(key);
        self.window
            .list()
            .iter()
            .find(|info| info.id == plugin_id)
            .and_then(|info| info.manifest.as_deref())
            .and_then(|manifest| {
                manifest
                    .auto_rules
                    .iter()
                    .find(|rule| rule.controls.contains(&api_key))
                    .map(|rule| rule.id.clone())
            })
            .unwrap_or_else(|| "default".to_owned())
    }

    fn arbitrate_plugin_automation(
        &self,
        ownership: &mut SessionOwnership,
        plugin_id: &str,
        key: ControlledStateKey,
    ) -> AutomationOutcome {
        let rule_id = self.resolve_plugin_rule_id(plugin_id, key);
        ownership.request_automation(key, AutomationOwner::new(plugin_id, rule_id))
    }

    fn execute_window_action_ref<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        action: WindowAction,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        let pid = action.plugin_id().to_owned();
        match action.kind {
            ActionKind::Player(cmd) => {
                if let Some(key) = crate::playback::controlled_state_key_for_command(&cmd)
                    && let Some(ownership) = ctx.ownership.as_deref_mut()
                {
                    match self.arbitrate_plugin_automation(ownership, &pid, key) {
                        AutomationOutcome::Applied => {}
                        AutomationOutcome::IgnoredManualTakeover
                        | AutomationOutcome::IgnoredByPreference { .. } => {
                            return out;
                        }
                        AutomationOutcome::ConflictPending {
                            active_owner,
                            challenger,
                        } => {
                            out.push_toast(
                                crate::i18n::automation_conflict_notice(
                                    self.locale,
                                    key,
                                    &active_owner,
                                    &challenger,
                                ),
                                false,
                            );
                            out.effects.push(PluginSideEffect::AutomationConflict {
                                key,
                                active_owner,
                                challenger,
                            });
                            return out;
                        }
                    }
                }
                out.domain.playback_changed = true;
                if let Err(err) = ctx.player.execute(cmd) {
                    log::warn!("player command failed: {err:#}");
                    out.push_toast(
                        crate::i18n::player_action_error_label(self.locale, &err),
                        true,
                    );
                }
            }
            ActionKind::StopPlayback => {
                save_player_progress_sync(
                    ctx.player,
                    ctx.store,
                    ctx.settings.resume_playback,
                    self.stream.scoped_released,
                    ctx.settings.privacy_mode,
                );
                if let Err(err) = ctx.player.stop() {
                    log::warn!("stop playback command failed: {err:#}");
                }
                ctx.player.release_scoped();
                self.window.clear_active_stream();
                self.stream.scoped_released = false;
                self.stream.stream_plugin = None;
                self.stream.clear_playlist();
                self.stream.clear_resolved_timeline();
                self.stream.active_stream_meta = None;
                self.clear_last_state_snapshot();
                out.merge(self.reset_timed_overlays());
                out.domain.stream_meta_cleared = true;
                out.domain.playback_changed = true;
                out.effects.push(PluginSideEffect::PlaybackStopped);
                let closed = self.window.broadcast(&HostEvent::MediaClosed {
                    generation: self.window.generation(),
                });
                out.merge(self.apply_poll_report_ref(ctx, closed, now));
            }
            ActionKind::StepQueue { delta } => {
                out.domain.playback_changed = true;
                out.effects
                    .push(PluginSideEffect::StepMedia { delta, wrap: true });
            }
            ActionKind::ToggleFavorite => {
                if ctx.player.may_share_current_identity()
                    && let Some(uri) = ctx.player.current_media_uri()
                {
                    ctx.store.toggle_favorite(&uri);
                    out.domain.favorites_changed = true;
                    out.domain.catalog_changed = true;
                }
            }
            ActionKind::CycleAspect => {
                if let Some(ownership) = ctx.ownership.as_deref_mut() {
                    match self.arbitrate_plugin_automation(
                        ownership,
                        &pid,
                        ControlledStateKey::AspectRatio,
                    ) {
                        AutomationOutcome::Applied => {}
                        AutomationOutcome::IgnoredManualTakeover
                        | AutomationOutcome::IgnoredByPreference { .. } => {
                            return out;
                        }
                        AutomationOutcome::ConflictPending {
                            active_owner,
                            challenger,
                        } => {
                            out.push_toast(
                                crate::i18n::automation_conflict_notice(
                                    self.locale,
                                    ControlledStateKey::AspectRatio,
                                    &active_owner,
                                    &challenger,
                                ),
                                false,
                            );
                            out.effects.push(PluginSideEffect::AutomationConflict {
                                key: ControlledStateKey::AspectRatio,
                                active_owner,
                                challenger,
                            });
                            return out;
                        }
                    }
                }
                let next = ctx.player.state().aspect.next();
                out.domain.playback_changed = true;
                if let Err(err) = ctx
                    .player
                    .execute(iris_core::player::Command::SetAspect(next))
                {
                    log::warn!("cycle aspect command failed: {err:#}");
                    out.push_toast(
                        crate::i18n::player_action_error_label(self.locale, &err),
                        true,
                    );
                }
            }
            ActionKind::TakeScreenshot => {
                out.effects.push(PluginSideEffect::TakeScreenshot);
            }
            ActionKind::ToggleFullscreen => {
                out.effects.push(PluginSideEffect::ToggleFullscreen);
            }
            ActionKind::SetAlwaysOnTop { enabled } => {
                out.effects
                    .push(PluginSideEffect::SetAlwaysOnTop { enabled });
            }
            ActionKind::QueueRemove { index } => {
                out.effects.push(PluginSideEffect::QueueRemove { index });
            }
            ActionKind::QueueClear => {
                out.effects.push(PluginSideEffect::QueueClear);
            }
            ActionKind::QueuePlayIndex { index } => {
                out.effects.push(PluginSideEffect::QueuePlayIndex { index });
            }
            ActionKind::SetQueueOrder { order } => {
                out.effects.push(PluginSideEffect::SetQueueOrder { order });
            }
            ActionKind::OpenSourceEntry {
                source_id,
                entry_id,
                variant,
                title,
            } => {
                let sources = self.window.media_sources();
                if owns_media_source(&sources, &pid, &source_id) {
                    out.effects.push(PluginSideEffect::OpenSourceEntry {
                        plugin_id: pid,
                        source_id,
                        entry_id,
                        variant,
                        title,
                    });
                } else {
                    log::warn!(
                        "rejecting OpenSourceEntry from `{pid}` targeting unowned source `{source_id}`"
                    );
                }
            }
            ActionKind::OpenSourceFolder {
                source_id,
                folder_id,
            } => {
                let sources = self.window.media_sources();
                if owns_media_source(&sources, &pid, &source_id) {
                    out.effects.push(PluginSideEffect::OpenSourceFolder {
                        plugin_id: pid,
                        source_id,
                        folder_id,
                    });
                } else {
                    log::warn!(
                        "rejecting OpenSourceFolder from `{pid}` targeting unowned source `{source_id}`"
                    );
                }
            }
            ActionKind::QueueAdd { items, play_next } => {
                let sources = self.window.media_sources();
                if let Some(queue_items) = convert_owned_queue_items(&sources, &pid, items) {
                    if !queue_items.is_empty() {
                        out.effects.push(PluginSideEffect::QueueAdd {
                            items: queue_items,
                            play_next,
                        });
                    }
                } else {
                    log::warn!("rejecting QueueAdd from `{pid}` containing unowned source_id");
                }
            }
            ActionKind::SwitchVariant { variant_id } => {
                if self
                    .stream
                    .active_stream_meta
                    .as_ref()
                    .is_some_and(|meta| meta.plugin_id.as_deref() == Some(pid.as_str()))
                {
                    out.effects
                        .push(PluginSideEffect::SwitchVariant { variant_id });
                } else {
                    log::warn!(
                        "rejecting SwitchVariant from `{pid}`: active stream belongs to another source"
                    );
                }
            }
            ActionKind::ShowToast { message } => {
                out.domain.modal_changed = true;
                if !self.modal.fail_submission_for(&pid, Some(&message))
                    || self.window.active_modal().is_none_or(|(p, _)| p != pid)
                {
                    out.push_toast(message, false);
                }
            }
            ActionKind::ShowOsd { message } => {
                out.effects.push(PluginSideEffect::ShowOsd { message });
            }
            ActionKind::FocusSidebar { open, mode } => {
                out.effects
                    .push(PluginSideEffect::FocusSidebar { open, mode });
            }
            ActionKind::CopyToClipboard { text } => {
                out.effects.push(PluginSideEffect::CopyToClipboard { text });
            }
            ActionKind::ActivatePreset { active } => {
                out.effects.push(PluginSideEffect::ActivatePluginPreset {
                    plugin_id: pid,
                    active,
                });
            }
            ActionKind::RefreshSource { source_id } => {
                out.effects.push(PluginSideEffect::RefreshSource {
                    plugin_id: pid,
                    source_id,
                });
            }
            ActionKind::Enhancement(request) => {
                match execute_enhancement_step(
                    &mut self.window,
                    ctx.player,
                    ctx.store,
                    request,
                    self.locale,
                ) {
                    EnhancementStep::Done(step_out) => out.merge(step_out),
                    EnhancementStep::Effect(effect, step_out) => {
                        out.merge(step_out);
                        let (nested, eff_out) = apply_ready_effect_step(
                            &mut self.window,
                            ctx.player,
                            ctx.store,
                            &mut self.overlay_frame,
                            effect,
                            now,
                            self.locale,
                        );
                        out.merge(eff_out);
                        for rep in nested {
                            out.merge(self.apply_poll_report_ref(ctx, rep, now));
                        }
                    }
                    EnhancementStep::NestedReports(reports, step_out) => {
                        out.merge(step_out);
                        for rep in reports {
                            out.merge(self.apply_poll_report_ref(ctx, rep, now));
                        }
                    }
                }
            }
        }
        out
    }

    fn apply_notice_ref<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        notice: Notice,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        match notice {
            Notice::Page {
                binding,
                generation,
                request,
                page,
            } => {
                if !binding.is_live() || generation.context != self.window.generation().context {
                    return out;
                }
                let pid = &binding.installed.plugin_id;
                let Some(append) = self.browse.take_page(
                    ctx.active_source,
                    pid,
                    request,
                    &page.page.source_id,
                    now,
                ) else {
                    return out;
                };
                if self
                    .browse
                    .view
                    .as_ref()
                    .is_none_or(|(p, v)| p != pid || *v != page.view)
                {
                    return out;
                }
                if let ActiveSource::Plugin(view) = ctx.active_source {
                    if view.plugin_id != *pid || view.source_id != page.page.source_id {
                        return out;
                    }
                    let p = &page.page;
                    view.error = None;
                    view.has_loaded = true;
                    view.stale_listing = false;
                    view.folder_id = p.folder_id.clone();
                    view.parent_id = p.parent_id.clone();
                    view.title = p.title.clone();
                    view.authenticated = p.authenticated;
                    view.auth_hint = p.auth_hint.clone();
                    view.next_page = p.next_page.clone();
                    if !append {
                        view.breadcrumbs = p.breadcrumbs.clone();
                        self.browse.clear_pages();
                        self.browse.source_filters = p.filters.clone();
                        self.browse.filter_values = p
                            .filters
                            .iter()
                            .filter_map(|f| {
                                f.selected
                                    .as_ref()
                                    .map(|value| (f.id.clone(), value.clone()))
                            })
                            .collect();
                    } else if !p.breadcrumbs.is_empty() {
                        view.breadcrumbs = p.breadcrumbs.clone();
                    }
                    let pid_saved = pid.clone();
                    let source_id_saved = p.source_id.clone();
                    let folder_id_saved = p.folder_id.clone();
                    if !ctx.settings.privacy_mode {
                        ctx.store.backfill_plugin_recent_titles(
                            pid,
                            &p.source_id,
                            p.entries.iter().map(|e| (e.id.as_str(), e.name.as_str())),
                        );
                    }
                    self.browse.page_binding = Some(binding);
                    self.browse.push_page(page);
                    self.browse.save_last_seen(
                        &pid_saved,
                        &source_id_saved,
                        folder_id_saved.as_deref(),
                    );
                    out.domain.catalog_changed = true;
                    out.domain.catalog_pagination = append;
                }
            }
            Notice::Playback {
                binding,
                generation,
                ticket,
                mut playback,
                playlist,
                timeline,
            } => {
                let (start_position_secs, chapters, heat, skip) = match timeline {
                    Some(meta) => (
                        meta.start_position_secs,
                        meta.chapters,
                        meta.heat,
                        meta.skip,
                    ),
                    None => (None, Vec::new(), Vec::new(), Vec::new()),
                };
                if !binding.is_live()
                    || generation != self.window.generation()
                    || ticket.cancel.is_cancelled()
                {
                    return out;
                }
                let pid = &binding.installed.plugin_id;
                let Some(StreamReply::Requested {
                    source_id,
                    entry_id,
                    title: fallback_title,
                }) = self.browse.accept_stream(pid, Some(ticket.id), now)
                else {
                    return out;
                };
                if playback.title.trim().is_empty() {
                    playback.title = fallback_title.unwrap_or_default();
                }
                let requested_target = match &ticket.target {
                    RequestTarget::Resolve { source, entry, .. } => {
                        Some((source.as_str(), entry.as_str()))
                    }
                    _ => None,
                };
                let playlist_current = resolve_playlist_current(
                    &playlist,
                    playback.source_id.as_deref(),
                    playback.entry_id.as_deref(),
                    requested_target,
                );
                let (uri, private, variant) = match &ticket.target {
                    RequestTarget::Resolve {
                        source,
                        entry,
                        variant,
                    } if *source == source_id && *entry == entry_id => (
                        MediaUri::Plugin {
                            plugin_id: pid.clone(),
                            source_id,
                            entry_id,
                        },
                        false,
                        variant.clone(),
                    ),
                    RequestTarget::Url { .. } => (
                        MediaUri::HttpUrl("https://plugin.invalid/private".into()),
                        true,
                        None,
                    ),
                    _ => return out,
                };
                save_player_progress_sync(
                    ctx.player,
                    ctx.store,
                    ctx.settings.resume_playback,
                    self.stream.scoped_released,
                    ctx.settings.privacy_mode,
                );
                let stored_resume = if !private && ctx.settings.resume_playback && !playback.is_live
                {
                    ctx.store.resume(&uri)
                } else {
                    0.
                };
                let resume = if stored_resume > 0. {
                    stored_resume
                } else if !playback.is_live {
                    start_position_secs
                        .filter(|s| s.is_finite() && *s > 0.)
                        .unwrap_or(0.)
                } else {
                    0.
                };
                if playback.chapters.is_empty() && !chapters.is_empty() {
                    playback.chapters = chapters
                        .into_iter()
                        .map(|c| iris_core::player::Chapter {
                            time: c.start_ms.0 as f64 / 1000.,
                            title: c.title,
                        })
                        .collect();
                }
                let has_resolved_chapters = !playback.chapters.is_empty();
                let stream_variants = playback.variants.clone();
                let resolved_variant = playback.active_variant.clone();
                let playback_source_id = playback.source_id.clone();
                let playback_entry_id = playback.entry_id.clone();
                let settings = ctx.settings;
                let player = &mut *ctx.player;
                let admitted = self
                    .window
                    .admit_playback(pid, generation, playback, |scoped| {
                        player.open_scoped(scoped, uri.clone(), settings, resume)
                    });
                out.domain.playback_changed = true;
                match admitted {
                    Ok(Ok(())) => {
                        ctx.player.set_private_identity(private);
                        self.stream.scoped_released = false;
                        self.stream.stream_plugin = Some(pid.clone());
                        let same_playlist =
                            self.stream
                                .playlist_binding
                                .as_ref()
                                .is_some_and(|b| b.installed.plugin_id == *pid)
                                && self.stream.playlist.len() == playlist.len()
                                && self.stream.playlist.iter().zip(playlist.iter()).all(
                                    |(a, b)| a.source_id == b.source_id && a.entry_id == b.entry_id,
                                );
                        self.stream.playlist_current = playlist_current;
                        self.stream.playlist = playlist;
                        self.stream.playlist_binding = Some(binding.clone());
                        if !same_playlist {
                            self.stream.playlist_shuffle_plan.clear();
                        }
                        self.stream.clear_resolved_timeline();
                        if has_resolved_chapters {
                            out.domain.timeline_changed = true;
                        }
                        if !heat.is_empty() || !skip.is_empty() {
                            self.stream.resolved_timeline = Some((binding.clone(), heat, skip));
                            out.domain.timeline_changed = true;
                        }
                        self.stream.active_stream_meta = match uri {
                            MediaUri::Plugin {
                                plugin_id,
                                source_id,
                                entry_id,
                            } => {
                                let entry_variants = match &*ctx.active_source {
                                    ActiveSource::Plugin(view)
                                        if view.plugin_id == plugin_id
                                            && view.source_id == source_id =>
                                    {
                                        self.browse
                                            .find_entry(&source_id, &entry_id)
                                            .map(|e| e.variants.clone())
                                            .unwrap_or_default()
                                    }
                                    _ => Vec::new(),
                                };
                                Some(ActiveStreamMeta {
                                    variants: prefer_fresh_stream_variants(
                                        stream_variants,
                                        entry_variants,
                                    ),
                                    plugin_id: Some(plugin_id),
                                    source_id: Some(source_id),
                                    entry_id: Some(entry_id),
                                    active_variant: variant.or(resolved_variant),
                                })
                            }
                            _ if !stream_variants.is_empty()
                                || playback_source_id.is_some()
                                || playback_entry_id.is_some() =>
                            {
                                Some(ActiveStreamMeta {
                                    variants: stream_variants,
                                    plugin_id: Some(pid.clone()),
                                    source_id: playback_source_id,
                                    entry_id: playback_entry_id,
                                    active_variant: resolved_variant,
                                })
                            }
                            _ => None,
                        };
                        out.effects.push(PluginSideEffect::MediaOpenSucceeded);
                        let status_report = self.window.notify_stream_status(pid, Some(ticket.id));
                        out.merge(self.apply_poll_report_ref(ctx, status_report, now));
                    }
                    Ok(Err(error)) => {
                        log::warn!("open_scoped failed for {pid}: {error:#}");
                        out.effects
                            .push(PluginSideEffect::MediaOpenFailed { show_toast: true });
                        out.push_toast(
                            self.locale.pick(
                                "无法打开插件媒体，请检查网络或鉴权状态",
                                "Failed to open plugin media; check network or login status",
                            ),
                            true,
                        );
                    }
                    Err(code) => {
                        log::warn!("admit_playback rejected for {pid}: {code:?}");
                        let show_toast =
                            code != ErrorCode::Cancelled && code != ErrorCode::StaleHandle;
                        out.effects
                            .push(PluginSideEffect::MediaOpenFailed { show_toast });
                        if show_toast {
                            out.push_toast(
                                self.locale.pick(
                                    "无法打开插件媒体，请检查网络或鉴权状态",
                                    "Failed to open plugin media; check network or login status",
                                ),
                                true,
                            );
                        }
                    }
                }
            }
            Notice::SourceError {
                plugin,
                request,
                error,
            } => {
                log::warn!(
                    "plugin source error ({plugin}, req={request:?}, kind={:?}, focus={:?}): {}",
                    error.kind,
                    error.focus_field,
                    error.message
                );
                let detail = error.message.clone();
                let (matched_source, err_out) =
                    self.handle_source_error(ctx.active_source, &plugin, request, error);
                out.merge(err_out);
                if !matched_source {
                    out.push_toast(format!("{plugin} · {detail}"), false);
                }
            }
            Notice::Error {
                plugin,
                request,
                code,
                message,
            } => {
                if code == ErrorCode::Cancelled {
                    log::debug!(
                        "plugin error ({}, req={request:?}): {code:?} {message:?}",
                        plugin.as_deref().unwrap_or("unknown")
                    );
                } else {
                    log::warn!(
                        "plugin error ({}, req={request:?}): {code:?} {message:?}",
                        plugin.as_deref().unwrap_or("unknown")
                    );
                }
                let has_modal = self.window.active_modal().is_some();
                if self
                    .consent
                    .on_request_error(request, code, has_modal, &mut self.modal)
                {
                    out.domain.consent_changed = true;
                } else if request.is_none()
                    && let Some(pid) = plugin.as_deref()
                    && self.modal.fail_submission_for(pid, None)
                {
                    out.domain.modal_changed = true;
                }
                let detail = message
                    .unwrap_or_else(|| crate::i18n::error_code_label(self.locale, code).to_owned());
                let matched_source = if let (Some(pid), Some(id)) = (plugin.as_deref(), request) {
                    let (matched, err_out) = self.handle_source_error(
                        ctx.active_source,
                        pid,
                        id,
                        SourceError {
                            message: detail.clone(),
                            kind: iris_api::SourceErrorKind::Network,
                            focus_field: None,
                        },
                    );
                    out.merge(err_out);
                    matched
                } else {
                    false
                };
                if should_fallback_error_toast(matched_source, code) {
                    let fallback = self.locale.pick("插件", "Plugin");
                    out.push_toast(
                        format!("{} · {detail}", plugin.as_deref().unwrap_or(fallback)),
                        false,
                    );
                }
            }
            Notice::Browser {
                binding,
                generation,
                url,
                ..
            } => {
                if binding.is_live() && generation.context == self.window.generation().context {
                    out.effects.push(PluginSideEffect::OpenExternalUrl(url));
                }
            }
            Notice::Review(review) => {
                out.merge(self.consent.accept_review(&self.window, review, now));
            }
            Notice::Origin(origin) => {
                out.merge(self.consent.accept_origin(&self.window, origin));
            }
            Notice::OriginClosed(id) => {
                let has_modal = self.window.active_modal().is_some();
                out.merge(self.consent.close_origin(id, has_modal, &mut self.modal));
            }
            Notice::Installed(record) => {
                self.clear_plugin_github_state(&record.plugin_id);
                let has_modal = self.window.active_modal().is_some();
                let name = self.display_name(&record.plugin_id);
                out.merge(self.consent.on_installed(
                    &name,
                    has_modal,
                    &mut self.modal,
                    self.locale,
                ));
            }
            Notice::UninstallFailed {
                plugin,
                keep_data,
                code,
            } => {
                let name = self.display_name(&plugin);
                let reason = crate::i18n::error_code_label(self.locale, code);
                let msg = match (self.locale, keep_data) {
                    (iris_core::locale::UiLocale::ZhHans, true) => {
                        format!("未能保留数据并删除插件 {name}（{reason}），请重试")
                    }
                    (iris_core::locale::UiLocale::ZhHans, false) => {
                        format!("插件 {name} 删除未完成（{reason}），部分数据可能已清除，请重试")
                    }
                    (iris_core::locale::UiLocale::En, true) => {
                        format!(
                            "Could not remove {name} and retain its data ({reason}). Please retry."
                        )
                    }
                    (iris_core::locale::UiLocale::En, false) => {
                        format!(
                            "Removal of {name} was incomplete ({reason}). Some data may already be gone. Please retry."
                        )
                    }
                };
                out.push_toast(msg, true);
            }
            Notice::Uninstalled(plugin_id) => {
                let name = self.display_name(&plugin_id);
                self.cancel_pending_intents(Some(&plugin_id));
                self.clear_plugin_github_state(&plugin_id);
                out.merge(self.cleanup_playback_ref(ctx, Some(&plugin_id), None, now));
                out.merge(self.reconcile_active_source(ctx.active_source));
                out.domain.theme_changed = true;
                out.domain.presets_changed = true;
                out.domain.uninstalled_changed = true;
                out.effects.push(PluginSideEffect::ResetThumbnails);
                out.effects
                    .push(PluginSideEffect::PluginUninstalled(plugin_id));
                let msg = match self.locale {
                    iris_core::locale::UiLocale::ZhHans => format!("已删除插件 {name}"),
                    iris_core::locale::UiLocale::En => format!("Removed plugin {name}"),
                };
                out.push_toast(msg, false);
            }
            Notice::GithubUpdated {
                installed,
                version,
                manual,
            } => {
                self.clear_plugin_github_state(&installed.plugin_id);
                out.status_changed = true;
                out.domain.theme_changed = true;
                out.domain.presets_changed = true;
                if manual {
                    let name = self.display_name(&installed.plugin_id);
                    let msg = match self.locale {
                        iris_core::locale::UiLocale::ZhHans => {
                            format!("已将 {name} 更新至 v{version}")
                        }
                        iris_core::locale::UiLocale::En => {
                            format!("Updated {name} to v{version}")
                        }
                    };
                    out.push_toast(msg, false);
                }
            }
            Notice::GithubEscalated {
                plugin_id,
                version,
                new_permissions,
                network_changed,
                prior_manifest_unavailable,
            } => {
                self.record_github_escalated(
                    plugin_id.clone(),
                    version.clone(),
                    new_permissions,
                    network_changed,
                );
                out.status_changed = true;
                let plugin_id = self.display_name(&plugin_id);
                let message = match (self.locale, prior_manifest_unavailable) {
                    (iris_core::locale::UiLocale::ZhHans, true) => {
                        format!("插件 {plugin_id} v{version}：无法确认已安装版本，需要人工确认")
                    }
                    (iris_core::locale::UiLocale::ZhHans, false) => {
                        format!("插件 {plugin_id} 发现新版本 v{version}，需确认新增权限后升级")
                    }
                    (iris_core::locale::UiLocale::En, true) => format!(
                        "Plugin {plugin_id} v{version}: could not verify prior version; manual confirmation required"
                    ),
                    (iris_core::locale::UiLocale::En, false) => format!(
                        "Plugin {plugin_id} v{version} available; review new permissions to upgrade"
                    ),
                };
                out.push_toast(message, false);
            }
            Notice::GithubPolicyUpdated(installed) => {
                self.on_github_policy_updated(
                    &installed.plugin_id,
                    installed
                        .github
                        .as_ref()
                        .is_some_and(|gh| gh.auto_update && !gh.is_pinned()),
                );
                out.status_changed = true;
            }
            Notice::Commands(_) => {}
        }
        out
    }
}

/// Compares `prev` against live playback + workspace state by reference without building a
/// [`PlaybackSnapshot`], skipping only `position` and `cache_duration` (matching
/// [`state_changed_meaningfully`]). Exhaustive destructuring guarantees any newly added
/// `PlaybackSnapshot` field must be wired here at compile time.
fn snapshot_matches_live_state<P: SessionPort>(
    prev: &PlaybackSnapshot,
    last_media_uri: Option<&MediaUri>,
    player: &P,
    store: &Store,
    media_id: Id,
    meta: &WorkspaceSnapshotMeta,
) -> bool {
    let st = player.state();
    let expected_kind = player.kind().map(|k| match k {
        Kind::Video => MediaKind::Video,
        Kind::Photo => MediaKind::Photo,
        Kind::Audio => MediaKind::Audio,
    });
    let expected_media = expected_kind.map(|_| media_id);

    let PlaybackSnapshot {
        media,
        uri,
        title,
        kind,
        position: _,
        duration,
        paused,
        volume,
        muted,
        speed,
        favorite,
        chapter,
        is_live,
        buffering,
        tracks,
        video_width,
        video_height,
        hwdec,
        subs_visible,
        sub_delay,
        fullscreen,
        ab_start,
        ab_end,
        chapters,
        loop_file,
        on_eof,
        aspect,
        rotation,
        hflip,
        vflip,
        audio_delay,
        sub_pos,
        secondary_subs_visible,
        secondary_sub_track,
        ended,
        cache_duration: _,
        max_volume,
        video_fps,
        video_codec,
        audio_codec,
        always_on_top,
        sidebar_open,
        sidebar_mode,
        locale,
        theme_mode,
        queue_len,
        queue_index,
        queue_order,
    } = prev;

    // Cheap scalar checks first so mismatches bail before touching strings, tracks, or `Store`.
    if *media != expected_media
        || *kind != expected_kind
        || *duration != st.duration
        || *paused != st.paused
        || *volume != st.volume
        || *muted != st.muted
        || *speed != st.speed
        || *chapter != u32::try_from(st.current_chapter).ok()
        || *is_live != st.is_live
        || *buffering != st.buffering
        || *video_width != u32::try_from(st.video_size.0).ok().filter(|&v| v > 0)
        || *video_height != u32::try_from(st.video_size.1).ok().filter(|&v| v > 0)
        || *subs_visible != st.subs_visible
        || *sub_delay != st.sub_delay
        || *fullscreen != meta.fullscreen
        || *ab_start != st.ab_start
        || *ab_end != st.ab_end
        || *loop_file != st.loop_file
        || *rotation != st.rotation as i32
        || *hflip != st.hflip
        || *vflip != st.vflip
        || *audio_delay != st.audio_delay
        || *sub_pos != st.sub_pos
        || *secondary_subs_visible != st.secondary_subs_visible
        || *secondary_sub_track != st.secondary_sub.parse::<i64>().ok()
        || *ended != st.ended
        || *max_volume != st.max_volume
        || *video_fps != meta.video_fps
        || *always_on_top != meta.always_on_top
        || *sidebar_open != meta.sidebar_open
        || *queue_len != meta.queue_len
        || *queue_index != meta.queue_index
        || tracks.len() != st.tracks.len()
        || chapters.len() != st.chapters.len()
    {
        return false;
    }

    if hwdec.as_deref() != (!st.hwdec.trim().is_empty()).then_some(st.hwdec.as_str())
        || aspect.as_deref() != Some(aspect_wire_name(st.aspect))
        || *video_codec != meta.video_codec
        || *audio_codec != meta.audio_codec
        || sidebar_mode.as_deref() != Some(sidebar_wire_name(meta.sidebar_mode))
        || locale.as_deref() != (!meta.locale.is_empty()).then_some(meta.locale.as_str())
        || theme_mode.as_deref()
            != (!meta.theme_mode.is_empty()).then_some(meta.theme_mode.as_str())
        || queue_order.as_deref() != Some(queue_order_wire_name(meta.queue_order))
        || on_eof.as_deref() != Some(meta.on_eof.wire_name())
    {
        return false;
    }

    let cur_uri = player.current_media_uri();
    let cur_fav = cur_uri.as_ref().is_some_and(|u| store.is_favorite(u));
    if *favorite != cur_fav {
        return false;
    }

    let identity = cur_uri
        .as_ref()
        .filter(|u| player.may_share_current_identity() && u.may_share_identity());
    match (uri.as_ref(), identity) {
        (None, None) => {}
        (Some(_), Some(cur)) if last_media_uri == Some(cur) => {}
        _ => return false,
    }

    let expected_title: Option<Cow<'_, str>> = if identity.is_some() {
        player
            .current()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy())
            .or_else(|| player.current_title().map(Cow::Borrowed))
    } else {
        None
    };
    if title.as_deref() != expected_title.as_deref() {
        return false;
    }

    let hide_external_titles = identity.is_none();
    for (pt, st_t) in tracks.iter().zip(st.tracks.iter()) {
        let kind_str = match st_t.kind {
            TrackKind::Audio => "audio",
            TrackKind::Sub => "sub",
        };
        let title_str = if hide_external_titles && st_t.external {
            ""
        } else {
            st_t.title.as_str()
        };
        if pt.id != st_t.id
            || pt.kind != kind_str
            || pt.title != title_str
            || pt.lang != st_t.lang
            || pt.codec != st_t.codec
            || pt.selected != st_t.selected
            || pt.external != st_t.external
        {
            return false;
        }
    }

    for (pc, sc) in chapters.iter().zip(st.chapters.iter()) {
        if pc.start_ms.0 != (sc.time.max(0.) * 1000.) as u64 || pc.title != sc.title {
            return false;
        }
    }

    true
}

pub(super) fn state_changed_meaningfully(prev: &PlaybackSnapshot, next: &PlaybackSnapshot) -> bool {
    let PlaybackSnapshot {
        media,
        uri,
        title,
        kind,
        position: _,
        duration,
        paused,
        volume,
        muted,
        speed,
        favorite,
        chapter,
        is_live,
        buffering,
        tracks,
        video_width,
        video_height,
        hwdec,
        subs_visible,
        sub_delay,
        fullscreen,
        ab_start,
        ab_end,
        chapters,
        loop_file,
        on_eof,
        aspect,
        rotation,
        hflip,
        vflip,
        audio_delay,
        sub_pos,
        secondary_subs_visible,
        secondary_sub_track,
        ended,
        cache_duration: _,
        max_volume,
        video_fps,
        video_codec,
        audio_codec,
        always_on_top,
        sidebar_open,
        sidebar_mode,
        locale,
        theme_mode,
        queue_len,
        queue_index,
        queue_order,
    } = prev;

    *media != next.media
        || *uri != next.uri
        || *title != next.title
        || *kind != next.kind
        || *duration != next.duration
        || *paused != next.paused
        || *volume != next.volume
        || *muted != next.muted
        || *speed != next.speed
        || *favorite != next.favorite
        || *chapter != next.chapter
        || *is_live != next.is_live
        || *buffering != next.buffering
        || *tracks != next.tracks
        || *video_width != next.video_width
        || *video_height != next.video_height
        || *hwdec != next.hwdec
        || *subs_visible != next.subs_visible
        || *sub_delay != next.sub_delay
        || *fullscreen != next.fullscreen
        || *ab_start != next.ab_start
        || *ab_end != next.ab_end
        || *chapters != next.chapters
        || *loop_file != next.loop_file
        || *on_eof != next.on_eof
        || *aspect != next.aspect
        || *rotation != next.rotation
        || *hflip != next.hflip
        || *vflip != next.vflip
        || *audio_delay != next.audio_delay
        || *sub_pos != next.sub_pos
        || *secondary_subs_visible != next.secondary_subs_visible
        || *secondary_sub_track != next.secondary_sub_track
        || *ended != next.ended
        || *max_volume != next.max_volume
        || *video_fps != next.video_fps
        || *video_codec != next.video_codec
        || *audio_codec != next.audio_codec
        || *always_on_top != next.always_on_top
        || *sidebar_open != next.sidebar_open
        || *sidebar_mode != next.sidebar_mode
        || *locale != next.locale
        || *theme_mode != next.theme_mode
        || *queue_len != next.queue_len
        || *queue_index != next.queue_index
        || *queue_order != next.queue_order
}

pub(super) fn owns_media_source(
    sources: &[(&str, &str, &SourceDescriptor)],
    plugin_id: &str,
    source_id: &str,
) -> bool {
    sources
        .iter()
        .any(|(owner_pid, _, src)| *owner_pid == plugin_id && src.id == source_id)
}

pub(super) fn convert_owned_queue_items(
    sources: &[(&str, &str, &SourceDescriptor)],
    plugin_id: &str,
    items: Vec<PlaylistEntry>,
) -> Option<Vec<QueueItem>> {
    let mut out = Vec::with_capacity(items.len());
    for entry in items {
        if !owns_media_source(sources, plugin_id, &entry.source_id) {
            return None;
        }
        let kind = match entry.kind {
            Some(SourceEntryKind::Audio) => Kind::Audio,
            Some(SourceEntryKind::Photo) => Kind::Photo,
            Some(SourceEntryKind::Video | SourceEntryKind::Live | SourceEntryKind::Folder)
            | None => Kind::Video,
        };
        out.push(QueueItem::new(
            MediaUri::Plugin {
                plugin_id: plugin_id.to_owned(),
                source_id: entry.source_id,
                entry_id: entry.entry_id,
            },
            entry.title,
            kind,
        ));
    }
    Some(out)
}

fn map_sidebar_mode_to_api(mode: SidebarMode) -> ApiSidebarTab {
    match mode {
        SidebarMode::Browse => ApiSidebarTab::Browse,
        SidebarMode::Playlist => ApiSidebarTab::Playlist,
    }
}

fn map_queue_order_to_api(order: QueueOrder) -> ApiQueueOrder {
    match order {
        QueueOrder::Sequential => ApiQueueOrder::Sequential,
        QueueOrder::RepeatAll => ApiQueueOrder::RepeatAll,
        QueueOrder::Shuffle => ApiQueueOrder::Shuffle,
    }
}

fn map_controlled_state_key_to_api(key: ControlledStateKey) -> AutoRuleStateKey {
    match key {
        ControlledStateKey::PlaybackSpeed => AutoRuleStateKey::PlaybackSpeed,
        ControlledStateKey::AspectRatio => AutoRuleStateKey::AspectRatio,
        ControlledStateKey::SubtitleSelection => AutoRuleStateKey::SubtitleSelection,
        ControlledStateKey::Deinterlace => AutoRuleStateKey::Deinterlace,
        ControlledStateKey::AudioEq => AutoRuleStateKey::AudioEq,
    }
}
