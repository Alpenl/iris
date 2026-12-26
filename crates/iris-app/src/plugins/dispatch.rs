//! Bounded `WindowSession::poll` draining, action/effect execution, and notice
//! routing for [`super::PluginController`].

use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use iris_api::v2::{
    AutoRuleStateKey, Capability, ErrorCode, Generation, HostEvent, Id,
    enhance::{Chapter as ApiChapter, HeatRange, SkipRange},
    source::{
        MediaDetails, PlaybackSnapshot, PlaybackStart, PlaylistEntry, SourceDescriptor,
        TrackSummary,
    },
};
use iris_api::{MediaKind, SourceEntryKind, StreamVariant};
use iris_core::catalog::QueueItem;
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::ownership::{AutomationOutcome, AutomationOwner, ControlledStateKey};
use iris_core::player::{Chapter, Command, ScopedStart, Track, TrackKind};
use iris_core::store::Store;
use iris_plugin_host::{
    AcceptedPage, ActionKind, Binding, Event as PluginEvent, Installed, Notice, Playback,
    PollReport, RequestTarget, RequestTicket, ResolvedTimelineMeta, SourceError, WindowAction,
};

use super::enhance::{EnhancementStep, apply_ready_effect_step, execute_enhancement_step};
use super::ports::{
    PluginBatchOutcome, PluginContext, PluginPlaybackMutation, PluginSideEffect, SessionPort,
};
use super::presets::{map_queue_order_to_api, map_sidebar_mode_to_api};
use super::sources::{
    ActiveSource, ActiveStreamMeta, PendingResolveRequest, prefer_fresh_stream_variants,
    should_fallback_error_toast,
};
use super::{
    PluginController, WorkspaceEventDigest, WorkspaceSnapshotMeta, aspect_wire_name,
    queue_order_wire_name, sidebar_wire_name,
};

impl PluginController {
    /// Monotonic `HubWorker` catalog snapshot revision last observed by the window session.
    pub fn catalog_revision(&self) -> u64 {
        self.window.catalog_revision()
    }

    /// Drains bounded `WindowSession` events, reconciles lifetimes, applies actions/effects/notices
    /// in deterministic order, and dispatches ready deferred commands.
    pub fn poll<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let report = self.window.poll();
        self.bind_current_file(ctx.player, ctx.settings);
        let mut out = self.reconcile_lifetimes_inner(&mut ctx, now);
        if self.owns_github_updater {
            out.merge(self.drain_github_updater_events_ref(&mut ctx, None));
        }
        out.merge(self.apply_poll_report(&mut ctx, report, now));
        out.merge(self.drain_pending_intents_ref(&mut ctx, now));
        self.reconcile_delivery();
        if !ctx.player.state().seek_status.is_step()
            && let Some(candidate) = self
                .browse
                .pending_resolve
                .as_mut()
                .and_then(|p| p.after_step.take())
        {
            out.merge(self.handle_playback_notice(&mut ctx, *candidate, now));
        }
        out
    }

    pub(crate) fn resume_variant_after_step(&self) {
        if self
            .browse
            .pending_resolve
            .as_ref()
            .is_some_and(|p| p.after_step.is_some())
            && let Some(wake) = self.window.waker()
        {
            wake();
        }
    }

    pub fn broadcast<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        event: PluginEvent,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.bind_current_file(ctx.player, ctx.settings);
        let report = self.window.broadcast(&event);
        self.apply_poll_report(&mut ctx, report, now)
    }

    pub fn announce_media_if_loaded<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        if !ctx.player.is_loaded() {
            return PluginBatchOutcome::default();
        }
        self.bind_current_file(ctx.player, ctx.settings);
        let cur_uri = ctx.player.current_media_uri();
        let snap = self.playback_snapshot(ctx.player, ctx.store);
        let Some(report) = self.window.announce_media_opened(snap.clone()) else {
            return PluginBatchOutcome::default();
        };
        self.last_state_media_uri = cur_uri;
        self.last_state_snapshot = Some(snap);
        self.apply_poll_report(&mut ctx, report, now)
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
        self.bind_current_file(ctx.player, ctx.settings);
        let report = self.window.broadcast(&ev);
        self.apply_poll_report(&mut ctx, report, now)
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
        let (any_read_state, any_read_chapters) = self.any_enabled_snapshot_caps();
        let snap = self.build_playback_snapshot(
            ctx.player,
            ctx.store,
            cur_uri.as_ref(),
            true,
            self.last_state_snapshot
                .as_ref()
                .map(|p| (p, self.last_state_media_uri.as_ref())),
        );
        if self
            .last_state_snapshot
            .as_ref()
            .is_some_and(|prev| !state_changed_meaningfully(prev, &snap))
        {
            self.last_state_media_uri = cur_uri;
            return PluginBatchOutcome::default();
        }
        self.last_state_media_uri = cur_uri;
        if !any_read_state && !any_read_chapters {
            self.last_state_snapshot = Some(snap);
            return PluginBatchOutcome::default();
        }
        self.last_state_snapshot = Some(snap.clone());
        let ev = HostEvent::StateChanged {
            generation: self.window.generation(),
            snapshot: snap,
        };
        self.bind_current_file(ctx.player, ctx.settings);
        let report = self.window.broadcast(&ev);
        self.apply_poll_report(&mut ctx, report, now)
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
        self.apply_poll_report(&mut ctx, report, now)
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
        self.apply_poll_report(&mut ctx, report, now)
    }

    pub fn broadcast_seeked<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        position: f64,
        now: Instant,
    ) -> PluginBatchOutcome {
        let (any_read_state, any_read_chapters) = self.any_enabled_snapshot_caps();
        if !any_read_state && !any_read_chapters {
            return PluginBatchOutcome::default();
        }
        let mut out = PluginBatchOutcome::default();
        if ctx.player.is_loaded() {
            let mut snap = if let Some(prev) = self.last_state_snapshot.as_ref()
                && snapshot_matches_live_state(
                    prev,
                    self.last_state_media_uri.as_ref(),
                    ctx.player,
                    ctx.store,
                    self.window.generation().media,
                    &self.workspace_meta,
                ) {
                let mut cloned = prev.clone();
                cloned.cache_duration = ctx.player.state().cache_duration();
                cloned
            } else {
                let cur_uri = ctx.player.current_media_uri();
                self.build_playback_snapshot(
                    ctx.player,
                    ctx.store,
                    cur_uri.as_ref(),
                    any_read_chapters,
                    self.last_state_snapshot
                        .as_ref()
                        .map(|p| (p, self.last_state_media_uri.as_ref())),
                )
            };
            snap.position = position;
            let _ = self.window.update_snapshot(snap);
        }
        if any_read_state {
            let ev = HostEvent::Seeked {
                generation: self.window.generation(),
                position,
            };
            let report = self.window.broadcast(&ev);
            out.merge(self.apply_poll_report(&mut ctx, report, now));
        }
        out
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
        self.apply_poll_report(&mut ctx, report, now)
    }

    pub fn broadcast_queue_changed<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let digest = self.workspace_meta.queue_digest();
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
        self.apply_poll_report(&mut ctx, report, now)
    }

    pub fn apply_poll_report<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        report: PollReport,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.reconcile_visit_providers();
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
        if let Some(error) = self.reconcile_playback_group(ctx.player, now) {
            out.merge(error);
        }
        if status_changed {
            out.domain.locations_reloaded = true;
            self.refresh_window_slot_cache();
        } else if dirty.theme {
            self.refresh_theme_summary();
        }
        if dirty.modal {
            self.modal.on_presentation(self.window.active_modal());
            out.domain.modal_changed = true;
        }
        for action in actions {
            if action.is_live(self.window.generation()) {
                out.merge(self.execute_window_action_ref(ctx, action, now));
            }
        }
        for effect in effects {
            out.merge(self.apply_ready_effect_ref(ctx, effect, now));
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
            out.merge(self.reconcile_playback_sources(ctx, now));
            out.merge(self.reconcile_active_source(ctx.active_source));
        }
        if !dirty.modal
            && active_modal_replied
            && self
                .window
                .active_modal()
                .is_some_and(|(pid, modal)| self.modal.is_submitting(pid, &modal.id))
        {
            self.modal.on_presentation(self.window.active_modal());
            out.domain.modal_changed = true;
        }
        out
    }

    fn apply_ready_effect_ref<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        effect: iris_plugin_host::ReadyEffect,
        now: Instant,
    ) -> PluginBatchOutcome {
        let (nested, mut out) = apply_ready_effect_step(
            &mut self.window,
            ctx.player,
            ctx.store,
            &mut self.overlay_frame,
            effect,
            now,
            self.locale,
        );
        for rep in nested {
            out.merge(self.apply_poll_report(ctx, rep, now));
        }
        out
    }

    fn execute_window_action_ref<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        mut action: WindowAction,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        let pid = action.plugin_id().to_owned();
        let binding = action.binding().clone();
        if matches!(action.kind, ActionKind::CycleAspect) {
            action.kind = ActionKind::Player(iris_core::player::Command::SetAspect(
                ctx.player.state().aspect.next(),
            ));
        }
        let automation = match &action.kind {
            ActionKind::Player(cmd) => {
                crate::playback::controlled_state_key_for_command(cmd).map(|key| {
                    (
                        key,
                        resolve_automation_owner(
                            &pid,
                            action.auto_rules(),
                            key,
                            action.rule_id.as_deref(),
                        )
                        .map(|owner| {
                            owner.for_installation(action.owner(), action.content_digest())
                        }),
                    )
                })
            }
            _ => None,
        };
        match action.kind {
            ActionKind::Player(cmd) => {
                if let Some((key, owner)) = automation {
                    let Some(owner) = owner else {
                        log::warn!(
                            "plugin playback change rejected: undeclared automation rule or control"
                        );
                        return out;
                    };
                    let Some(control) = ctx.ownership.as_mut() else {
                        log::warn!("plugin playback change rejected outside a playback session");
                        return out;
                    };
                    let (result, execution) = control.apply(ctx.player, owner, key, cmd);
                    match result {
                        AutomationOutcome::Applied | AutomationOutcome::Failed => match execution {
                            Ok(()) => out.domain.playback_changed = true,
                            Err(err) => out.push_toast(
                                crate::i18n::player_action_error_label(self.locale, &err),
                                true,
                            ),
                        },
                        AutomationOutcome::ConflictPending {
                            active_owner,
                            challenger,
                        } => {
                            out.effects.push(PluginSideEffect::AutomationConflict {
                                request: control.conflict_id(key),
                                key,
                                active_owner,
                                challenger,
                            });
                        }
                        AutomationOutcome::Deferred
                        | AutomationOutcome::IgnoredManualTakeover
                        | AutomationOutcome::IgnoredByPreference { .. } => {}
                    }
                    return out;
                }
                out.domain.playback_changed = true;
                let mut claim = ctx.playback_claim();
                let (command, pause) = match cmd {
                    Command::SetPaused(target) => (cmd, Some(target)),
                    Command::TogglePlayback => {
                        let (cmd, target) = claim.toggle_command(ctx.player.state());
                        (cmd, Some(target))
                    }
                    _ => (cmd, None),
                };
                let forward_frame = matches!(command, Command::FrameStep);
                let effect = match ctx.player.execute(command) {
                    Ok(effect) => effect,
                    Err(err) => {
                        log::warn!("player command failed: {err:#}");
                        out.push_toast(
                            crate::i18n::player_action_error_label(self.locale, &err),
                            true,
                        );
                        return out;
                    }
                };
                if let Some(control) = ctx.ownership.as_mut() {
                    control.on_transport_executed(forward_frame, effect);
                }
                if let Some(paused) = pause {
                    out.claimed_playback = claim.record_pause_intent(ctx.player, paused);
                    if let Some(control) = ctx.ownership.as_mut() {
                        *control.playback_claim = claim;
                    }
                    out.playback_mutation = Some(if paused {
                        PluginPlaybackMutation::Paused
                    } else {
                        PluginPlaybackMutation::Resumed
                    });
                } else if effect.repositions() && self.cancel_pending_variant() {
                    // Retire the candidate before this poll's notices. The backend
                    // seek event will advance the plugin epoch after this command batch.
                    out.effects.push(PluginSideEffect::MediaLoadCancelled);
                }
            }
            ActionKind::StopPlayback => {
                out.merge(self.stop_active_playback_ref(ctx, now));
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
            ActionKind::CycleAspect => unreachable!("normalized to SetAspect"),
            ActionKind::TakeScreenshot { allow_clipboard } => {
                out.effects
                    .push(PluginSideEffect::TakeScreenshot { allow_clipboard });
            }
            ActionKind::ToggleFullscreen => {
                out.effects.push(PluginSideEffect::ToggleFullscreen);
            }
            ActionKind::SetAlwaysOnTop { enabled } => {
                out.effects
                    .push(PluginSideEffect::SetAlwaysOnTop { enabled });
            }
            ActionKind::QueueRemove { revision, index } => {
                out.effects
                    .push(PluginSideEffect::QueueRemove { revision, index });
            }
            ActionKind::QueueClear => {
                out.effects.push(PluginSideEffect::QueueClear);
            }
            ActionKind::QueuePlayIndex { revision, index } => {
                out.effects
                    .push(PluginSideEffect::QueuePlayIndex { revision, index });
            }
            ActionKind::SetQueueOrder { order } => {
                out.effects.push(PluginSideEffect::SetQueueOrder { order });
            }
            ActionKind::OpenSourceEntry {
                start,
                source_id,
                entry_id,
                variant,
                title,
            } => {
                let sources = self.window.media_sources();
                if owns_media_source(&sources, &pid, &source_id) {
                    out.effects.push(PluginSideEffect::OpenSourceEntry {
                        start,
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
                let entries = owned_queue_entries(&self.window.media_sources(), &pid, items)
                    .ok_or(ErrorCode::Denied)
                    .and_then(|items| {
                        items
                            .into_iter()
                            .map(|entry| {
                                super::QueuedSourceEntry::from_command(self, &binding, entry)
                            })
                            .collect::<Result<Vec<_>, _>>()
                    });
                match entries {
                    Ok(items) if !items.is_empty() => out
                        .effects
                        .push(PluginSideEffect::QueueAdd { items, play_next }),
                    Ok(_) => {}
                    Err(code) => {
                        out.push_toast(crate::i18n::error_code_label(self.locale, code), true)
                    }
                }
            }
            ActionKind::SwitchVariant { variant_id } => {
                if self
                    .switchable_stream(ctx.player)
                    .is_some_and(|meta| meta.plugin_id.as_deref() == Some(pid.as_str()))
                {
                    out.effects
                        .push(PluginSideEffect::SwitchVariant { variant_id });
                } else {
                    log::warn!(
                        "rejecting SwitchVariant from `{pid}`: no switchable stream from this source"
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
            ActionKind::CheckDependency {
                request_id,
                dependency,
            } => self.check_dependency(&binding, request_id, &dependency),
            ActionKind::DeliverText {
                request_id,
                dependency,
                text,
            } => self.request_delivery(binding, request_id, &dependency, text, &mut out),
            ActionKind::ResolveDelivery {
                delivery_id,
                outcome,
            } => self.resolve_delivery(&binding, delivery_id, outcome),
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
                        out.merge(self.apply_ready_effect_ref(ctx, effect, now));
                    }
                    EnhancementStep::NestedReports(reports, step_out) => {
                        out.merge(step_out);
                        for rep in reports {
                            out.merge(self.apply_poll_report(ctx, rep, now));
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
        match notice {
            Notice::Page {
                binding,
                generation,
                request,
                page,
            } => self.handle_page_notice(ctx, binding, generation, request, page, now),
            Notice::Playback {
                binding,
                generation,
                ticket,
                playback,
                playlist,
                timeline,
            } => self.handle_playback_notice(
                ctx,
                PlaybackNoticePayload {
                    binding,
                    generation,
                    ticket,
                    playback,
                    playlist,
                    timeline,
                },
                now,
            ),
            Notice::SourceError {
                plugin,
                request,
                error,
            } => self.handle_source_error_notice(ctx.active_source, &plugin, request, error),
            Notice::Error {
                plugin,
                request,
                code,
                message,
            } => self.handle_error_notice(ctx.active_source, plugin, request, code, message),
            Notice::Browser {
                binding,
                generation,
                url,
                ..
            } => {
                let mut out = PluginBatchOutcome::default();
                if binding.is_live() && generation.context == self.window.generation().context {
                    out.effects.push(PluginSideEffect::OpenExternalUrl(url));
                }
                out
            }
            Notice::Review(review) => {
                let expected = self.take_review_dependency(review.id);
                if let Some(dep) = &expected {
                    let version = iris_api::ApiVersion::parse(&review.manifest.version);
                    if review.manifest.id != dep.id
                        || version.is_none()
                        || version < iris_api::ApiVersion::parse(&dep.min_version)
                        || !super::directory::supports_dependency_contract(dep, &review.manifest)
                        || !review.github.as_ref().is_some_and(|source| {
                            dep.github_spec.as_deref().is_some_and(|spec| {
                                spec.eq_ignore_ascii_case(&format!(
                                    "{}/{}",
                                    source.owner, source.repo
                                ))
                            })
                        })
                    {
                        let _ = self.window.dismiss_review(review.id);
                        let mut out = PluginBatchOutcome::default();
                        out.push_toast(
                            self.locale
                                .pick(
                                    "配套插件与声明不符",
                                    "Companion package does not match its declaration",
                                )
                                .to_owned(),
                            true,
                        );
                        return out;
                    }
                }
                let out = self.consent.accept_review(&self.window, review, now);
                if expected.is_some()
                    && let Some(r) = &mut self.consent.review
                {
                    r.selected.clear();
                }
                out
            }
            Notice::Origin(origin) => self.consent.accept_origin(&self.window, origin),
            Notice::OriginClosed(id) => {
                let has_modal = self.window.active_modal().is_some();
                self.consent.close_origin(id, has_modal, &mut self.modal)
            }
            Notice::Installed(record) => self.handle_installed_notice(record),
            Notice::UninstallFailed {
                plugin,
                keep_data,
                code,
            } => self.handle_uninstall_failed_notice(&plugin, keep_data, code),
            Notice::Uninstalled(plugin_id) => self.handle_uninstalled_notice(ctx, plugin_id, now),
            Notice::GithubUpdated {
                installed,
                version,
                manual,
            } => self.handle_github_updated_notice(installed, &version, manual),
            Notice::GithubEscalated {
                plugin_id,
                version,
                new_permissions,
                network_changed,
                prior_manifest_unavailable,
            } => self.handle_github_escalated_notice(
                plugin_id,
                version,
                new_permissions,
                network_changed,
                prior_manifest_unavailable,
            ),
            Notice::GithubPolicyUpdated(installed) => {
                self.on_github_policy_updated(
                    &installed.plugin_id,
                    installed
                        .github
                        .as_ref()
                        .is_some_and(|gh| gh.auto_update && !gh.is_pinned()),
                );
                PluginBatchOutcome {
                    status_changed: true,
                    ..Default::default()
                }
            }
            Notice::Commands(_) => PluginBatchOutcome::default(),
        }
    }

    fn handle_page_notice<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        binding: Arc<Binding>,
        generation: Generation,
        request: Id,
        page: Arc<AcceptedPage>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        if !binding.is_live() || generation.context != self.window.generation().context {
            return out;
        }
        let pid = &binding.installed.plugin_id;
        if let Some(result) = self.accept_group_page(ctx, &binding, request, &page, now) {
            return result;
        }
        if let Some(result) = self.accept_visit_page(&binding.installed, request, &page, now) {
            return result;
        }
        let Some(append) =
            self.browse
                .take_page(ctx.active_source, pid, request, &page.page.source_id, now)
        else {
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
        let ActiveSource::Plugin(view) = ctx.active_source else {
            return out;
        };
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
        self.browse
            .save_last_seen(&pid_saved, &source_id_saved, folder_id_saved.as_deref());
        out.domain.catalog_changed = true;
        out.domain.catalog_pagination = append;
        out
    }

    fn handle_playback_notice<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        payload: PlaybackNoticePayload,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        if !payload.binding.is_live()
            || payload.generation != self.window.generation()
            || payload.ticket.cancel.is_cancelled()
        {
            return out;
        }
        let Some(mut request) = self.browse.accept_stream(
            &payload.binding.installed.plugin_id,
            Some(payload.ticket.id),
            now,
        ) else {
            return out;
        };
        // The request owns the reply until the outcome of the step is
        // known. Replay through the same checks after a no-op.
        if request.intent.awaiting_handoff() && ctx.player.state().seek_status.is_step() {
            request.after_step = Some(Box::new(payload));
            self.browse.pending_resolve = Some(request);
            return out;
        }
        let PlaybackNoticePayload {
            binding,
            generation,
            ticket,
            mut playback,
            playlist,
            timeline,
        } = payload;
        let pid = &binding.installed.plugin_id;
        if playback.title.trim().is_empty() {
            playback.title = request.title.clone().unwrap_or_default();
        }
        let Some((uri, private)) = resolve_playback_ticket_target(&ticket.target, &request) else {
            return out;
        };
        if !request.accept_entry(playback.source_id.as_deref(), playback.entry_id.as_deref()) {
            // Both retries and quality changes may fall back to another quality, never another item.
            out.effects.push(PluginSideEffect::MediaLoadCancelled);
            out.push_toast(
                self.locale.pick(
                    "媒体条目已变更，无法继续打开",
                    "The resolved media item has changed",
                ),
                true,
            );
            return out;
        }
        if !private && !self.resolve_sources_authorized(&request) {
            out.effects.push(PluginSideEffect::MediaLoadCancelled);
            return out;
        }
        if let super::PlaybackOrigin::Switch { handoff, .. } = &mut request.intent.origin
            && handoff.is_none()
        {
            // The existing session remains interactive while the provider resolves.
            if self.switchable_stream(ctx.player).is_none()
                || ctx.player.current_media_uri().as_ref() != Some(&uri)
            {
                out.effects.push(PluginSideEffect::MediaLoadCancelled);
                return out;
            }
            let state = ctx.player.state();
            *handoff = Some(ScopedStart {
                position: if state.is_live { 0. } else { state.time_pos },
                paused: ctx.playback_claim().is_effectively_paused(state),
            });
        }
        let (start_position_secs, chapters, heat, skip) = match timeline {
            Some(meta) => (
                meta.start_position_secs,
                meta.chapters,
                meta.heat,
                meta.skip,
            ),
            None => (None, Vec::new(), Vec::new(), Vec::new()),
        };
        self.save_player_progress_sync(ctx);
        let start = request.intent.start.or(playback.default_start);
        let Some(approved) = approved_stream_start(
            &request.intent.origin,
            start,
            playback.is_live,
            start_position_secs,
            ctx.settings.resume_playback,
            || {
                if private || ctx.settings.privacy_mode {
                    0.
                } else {
                    request.intent.expected_entry.as_ref().map_or(0., |actual| {
                        ctx.store.resume(&super::sources::progress_uri(pid, actual))
                    })
                }
            },
        ) else {
            self.push_plugin_media_open_failed(&mut out, true);
            return out;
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
        let switching = request.intent.switching();
        let generation = if switching {
            // mpv's loadfile replace retires the old transport in begin_load.
            // An async stop immediately beforehand can instead stop the new file.
            let (advanced, outcome) = self.advance_media_epoch(ctx.player);
            out.merge(outcome);
            if !advanced {
                out.domain.playback_changed |= self.release_scoped_player(ctx.player);
                out.effects.push(PluginSideEffect::MediaLoadCancelled);
                return out;
            }
            self.window.generation()
        } else {
            generation
        };
        let admitted_meta = AdmittedStreamMeta {
            binding: binding.clone(),
            generation,
            uri: uri.clone(),
            stream_variants: std::mem::take(&mut playback.variants),
            resolved_variant: playback.active_variant.take(),
            playback_source_id: playback.source_id.take(),
            playback_entry_id: playback.entry_id.take(),
            folder_id: request.folder_id.clone(),
            details: playback.details.take().map(|details| *details),
            default_start: playback.default_start,
            playlist_index: playback.playlist_index,
            request,
            playlist,
            heat,
            skip,
        };
        let settings = ctx.settings;
        let player = &mut *ctx.player;
        let admitted = self
            .window
            .admit_playback(pid, generation, playback, |scoped| {
                player.open_scoped(scoped, uri, settings, approved)
            });
        out.domain.playback_changed = true;
        if switching && !matches!(admitted, Ok(Ok(()))) {
            self.release_scoped_player(ctx.player);
        }
        match admitted {
            Ok(Ok(())) => {
                ctx.player.set_private_identity(private);
                self.stream.scoped_released = false;
                self.stream.stream_plugin = Some(pid.clone());
                self.stream.opening = Some(Box::new(admitted_meta));
                out.effects.push(PluginSideEffect::MediaOpenSucceeded);
                let status_report = self.window.notify_stream_status(pid, Some(ticket.id));
                out.merge(self.apply_poll_report(ctx, status_report, now));
            }
            Ok(Err(error)) => {
                log::warn!("open_scoped failed for {pid}: {error:#}");
                self.remember_failed_resolve(admitted_meta.request);
                self.push_plugin_media_open_failed(&mut out, true);
            }
            Err(code) => {
                log::warn!("admit_playback rejected for {pid}: {code:?}");
                let show_toast = code != ErrorCode::Cancelled && code != ErrorCode::StaleHandle;
                if show_toast {
                    self.remember_failed_resolve(admitted_meta.request);
                }
                self.push_plugin_media_open_failed(&mut out, show_toast);
            }
        }
        out
    }

    fn push_plugin_media_open_failed(&self, out: &mut PluginBatchOutcome, show_toast: bool) {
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

    pub(crate) fn opening_queue_replay(
        &self,
        uri: &MediaUri,
    ) -> Option<crate::playback::QueueReplay> {
        let opening = self.stream.opening.as_ref()?;
        if &opening.uri != uri || !opening.is_current(self.window.generation()) {
            return None;
        }
        match &opening.request.intent.origin {
            super::PlaybackOrigin::Queue { replay, .. } => *replay,
            _ => None,
        }
    }

    /// A loadfile acknowledgement only starts the operation. Commit the selected item after
    /// the session filters obsolete backend events and confirms this media generation. Only
    /// a fresh item starts a new history entry and resets the one-shot stop policy.
    pub(crate) fn confirm_new_stream_item<P: SessionPort>(
        &mut self,
        player: &mut P,
        report: &mut crate::playback::PlaybackEventReport,
    ) -> Option<super::ConfirmedStreamItem> {
        use super::{ConfirmedStreamItem, PlaybackOrigin};

        // Retire candidates before the UI broadcasts a final pause/EOF. A late
        // resolver reply must not replace the next item or reopen the ended one.
        if player.state().ended || report.error_code.is_some() {
            self.cancel_pending_variant();
        }
        let opening = self.stream.opening.as_ref()?;
        let current = self.window.generation();
        if matches!(&opening.request.intent.origin, PlaybackOrigin::Group(group)
            if !self.group_provider_live(&group.plugin_id, &group.selected, group.provider_digest))
        {
            let _ = self.cancel_playback_group_with_player(player);
            return None;
        }
        if !opening.is_current(current) {
            self.stream.opening = None;
            return None;
        }
        if report.error_code.is_some() {
            let opening = self.stream.opening.take().expect("checked opening");
            self.remember_failed_resolve(opening.request);
            self.window.clear_active_stream();
            self.stream.stream_plugin = None;
            return None;
        }
        if !report.changes.loaded || !player.is_loaded() || !player.has_scoped_stream() {
            return None;
        }
        let uri = player.current_media_uri()?;
        if uri != opening.uri {
            return None;
        }
        let opening = self.stream.opening.take().expect("checked opening");
        let item = match &opening.request.intent.origin {
            PlaybackOrigin::Switch { .. } => None,
            PlaybackOrigin::Queue { replay, entry, .. } => Some(ConfirmedStreamItem::Queue {
                uri,
                replay: *replay,
                entry: entry.clone(),
            }),
            origin => {
                let row = match origin {
                    PlaybackOrigin::Selection { row, .. } => row.clone(),
                    PlaybackOrigin::Group(group) => group
                        .selected
                        .distinct_row(&group.plugin_id, &opening.request.entry_id),
                    _ => None,
                };
                Some(ConfirmedStreamItem::Source(super::SelectedSource {
                    uri,
                    row,
                }))
            }
        };
        if item.is_some()
            && let Some(PlaybackStart::At { seconds }) =
                opening.request.intent.start.or(opening.default_start)
            && (player.seekable() == Some(false)
                || (player.state().duration > 0. && seconds > player.state().duration))
        {
            report.osd_messages.push(
                self.locale
                    .pick("无法定位到指定时间", "Cannot seek to that position")
                    .into(),
            );
        }
        self.apply_admitted_playback(*opening);
        if item.is_none()
            && let Some(meta) = self.active_stream_meta()
            && let Some(index) = meta.reported_variant_index()
        {
            report.osd_messages.push(format!(
                "{} · {}",
                self.locale.pick("清晰度", "Quality"),
                meta.variants[index].label
            ));
        }
        item
    }

    fn apply_admitted_playback(&mut self, meta: AdmittedStreamMeta) {
        let AdmittedStreamMeta {
            binding,
            generation: _,
            uri,
            stream_variants,
            resolved_variant,
            playback_source_id,
            playback_entry_id,
            folder_id,
            mut details,
            default_start,
            playlist_index,
            request,
            mut playlist,
            heat,
            skip,
        } = meta;
        use super::PlaybackOrigin;
        let pid = &binding.installed.plugin_id;
        let mut fallback = match &request.intent.origin {
            PlaybackOrigin::Queue {
                entry: Some(entry), ..
            } => entry
                .metadata(self, &uri)
                .and_then(|(row, _)| row.details.clone()),
            _ => None,
        };
        let stream = &mut self.stream;
        let switching = request.intent.switching();
        let actual = request.intent.expected_entry.as_ref();
        let same_entry = actual.is_none_or(|(source, entry)| {
            *source == request.source_id && *entry == request.entry_id
        });
        // A resolver's current row describes the actual stream even when the
        // queue or an existing group owns navigation. Do not adopt its other rows.
        let resolved_index = playlist_index.map(|i| i as usize).or_else(|| {
            let requested = matches!(uri, MediaUri::Plugin { .. })
                .then_some((request.source_id.as_str(), request.entry_id.as_str()));
            super::resolve_playlist_current(
                &playlist,
                playback_source_id.as_deref(),
                playback_entry_id.as_deref(),
                requested,
            )
        });
        let matches_actual = |item: &PlaylistEntry| {
            actual
                .is_some_and(|(source, entry)| item.source_id == *source && item.entry_id == *entry)
        };
        let resolved_row = resolved_index
            .and_then(|index| playlist.get_mut(index))
            .filter(|row| matches_actual(row));
        if let Some(row) = &resolved_row {
            details = merge_media_details(details, row.details.clone());
        }
        let start = request
            .intent
            .start
            .or(default_start)
            .filter(|start| !matches!(start, PlaybackStart::At { .. }));
        match request.intent.origin {
            PlaybackOrigin::Switch { previous, .. } => fallback = previous.map(|d| *d),
            PlaybackOrigin::Queue { interrupted, .. } => {
                if !interrupted {
                    stream.clear_playlist();
                }
            }
            PlaybackOrigin::Occurrence {
                revision,
                index,
                shuffle,
            } => {
                if revision == stream.playlist_revision
                    && stream.playlist_binding.as_ref().is_some_and(|b| {
                        b.is_live()
                            && b.installed.installation_id == binding.installed.installation_id
                            && b.installed.digest == binding.installed.digest
                    })
                    && let Some(row) = stream.playlist.get(index)
                    && row.entry_id == request.entry_id
                    && row.source_id == request.source_id
                {
                    fallback = row.details.clone();
                    stream.playlist_shuffle = shuffle;
                    stream.playlist_current = Some(index);
                    stream.playlist_anchor = Some(uri.clone());
                }
            }
            origin => {
                let (entries, index, budget, snapshot) = match origin {
                    PlaybackOrigin::Group(group) => {
                        if let Some(row) = group.entries.get(group.index)
                            && matches_actual(row)
                        {
                            fallback = row.details.clone();
                        }
                        // Move the validated summaries and their budget as one unit.
                        (
                            group.entries,
                            Some(group.index),
                            Some(group.budget),
                            group.revision,
                        )
                    }
                    other => {
                        if let PlaybackOrigin::Selection {
                            details: Some(selected),
                            ..
                        } = other
                            && same_entry
                        {
                            details = merge_media_details(details, Some(*selected));
                            if let Some(row) = resolved_row {
                                // Preserve the selected directory cover and grant for replay.
                                row.details.clone_from(&details);
                            }
                        }
                        (playlist, resolved_index, None, None)
                    }
                };
                stream.clear_playlist();
                if let Some(index) = index.filter(|&i| i < entries.len()) {
                    stream.playlist_current = Some(index);
                    stream.playlist_anchor = Some(uri.clone());
                    stream.playlist_binding = Some(binding.clone());
                    stream.playlist_folder = folder_id.clone();
                    stream.playlist_start = start;
                    stream.playlist_budget = budget;
                    stream.playlist_snapshot = snapshot;
                    stream.playlist_shuffle.prepare(entries.len());
                    stream.playlist = entries;
                }
            }
        }
        let resolved_child = request.intent.expected_entry.filter(|_| !same_entry);
        let details = if same_entry || switching {
            merge_media_details(details, fallback)
        } else {
            details
        };
        stream.active_binding = Some(binding.clone());
        self.stream.clear_resolved_timeline();
        if !heat.is_empty() || !skip.is_empty() {
            self.stream.resolved_timeline = Some((binding.clone(), heat, skip));
        }
        self.stream.active_stream_meta = match uri {
            MediaUri::Plugin {
                plugin_id,
                source_id,
                entry_id,
            } => Some(ActiveStreamMeta {
                details,
                variants: prefer_fresh_stream_variants(
                    stream_variants,
                    request.intent.entry_variants,
                ),
                plugin_id: Some(plugin_id),
                source_id: Some(source_id),
                entry_id: Some(entry_id),
                folder_id,
                active_variant: resolved_variant,
                resolved_child,
            }),
            _ if !stream_variants.is_empty()
                || playback_source_id.is_some()
                || playback_entry_id.is_some() =>
            {
                Some(ActiveStreamMeta {
                    details,
                    variants: stream_variants,
                    plugin_id: Some(pid.to_owned()),
                    source_id: playback_source_id,
                    entry_id: playback_entry_id,
                    folder_id: None,
                    active_variant: resolved_variant,
                    resolved_child,
                })
            }
            _ => None,
        };
    }

    fn handle_source_error_notice(
        &mut self,
        active_source: &mut ActiveSource,
        plugin: &str,
        request: Id,
        error: SourceError,
    ) -> PluginBatchOutcome {
        log::warn!(
            "plugin source error ({plugin}, req={request:?}, kind={:?}, focus={:?}): {}",
            error.kind,
            error.focus_field,
            error.message
        );
        // SourceError always belongs to a host-issued request. The matching
        // request may already have finished on an origin review error before
        // the guest received OriginGranted(None) and sent its own failure.
        self.handle_source_error(active_source, plugin, request, error)
            .1
    }

    fn handle_error_notice(
        &mut self,
        active_source: &mut ActiveSource,
        plugin: Option<String>,
        request: Option<Id>,
        code: ErrorCode,
        message: Option<String>,
    ) -> PluginBatchOutcome {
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
        let mut out = PluginBatchOutcome::default();
        let detail =
            message.unwrap_or_else(|| crate::i18n::error_code_label(self.locale, code).to_owned());
        // Review and confirmation errors carry a host ID and no plugin.
        // A plugin's failure can only finish that plugin's source request,
        // even if its ID happens to match another review in this window.
        let matched_source = match (plugin.as_deref(), request) {
            (None, Some(id)) => {
                self.take_review_dependency(id);
                (out.domain.consent_changed, out.domain.modal_changed) =
                    self.consent.on_request_error(
                        id,
                        code,
                        self.window.active_modal().is_some(),
                        &mut self.modal,
                    );
                false
            }
            (Some(pid), Some(id)) => {
                let (matched, err_out) = self.handle_source_error(
                    active_source,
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
            }
            (Some(pid), None) => {
                out.domain.modal_changed = self.modal.fail_submission_for(pid, None);
                false
            }
            (None, None) => false,
        };
        if should_fallback_error_toast(matched_source, code) {
            let fallback = self.locale.pick("插件", "Plugin");
            out.push_toast(
                format!("{} · {detail}", plugin.as_deref().unwrap_or(fallback)),
                false,
            );
        }
        out
    }

    fn handle_installed_notice(&mut self, record: Installed) -> PluginBatchOutcome {
        if let Some(review) = &self.consent.review
            && review.summary.manifest.id == record.plugin_id
            && review.summary.digest == record.digest
            && self.consent.is_busy(review.summary.id)
        {
            for dep in &review.summary.manifest.dependencies {
                if review.selected.contains(&dep.id)
                    && !self
                        .github
                        .dependencies
                        .iter()
                        .any(|other| other.id == dep.id)
                {
                    self.github.dependencies.push_back(dep.clone());
                }
            }
        }
        self.clear_plugin_github_state(&record.plugin_id);
        let has_modal = self.window.active_modal().is_some();
        let name = self.display_name(&record.plugin_id);
        self.consent.on_installed(
            &record.plugin_id,
            record.digest,
            &name,
            has_modal,
            &mut self.modal,
            self.locale,
        )
    }

    fn handle_uninstall_failed_notice(
        &self,
        plugin: &str,
        keep_data: bool,
        code: ErrorCode,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        let name = self.display_name(plugin);
        let reason = crate::i18n::error_code_label(self.locale, code);
        let msg = match (self.locale, keep_data) {
            (iris_core::locale::UiLocale::ZhHans, true) => {
                format!("未能保留数据并删除插件 {name}（{reason}），请重试")
            }
            (iris_core::locale::UiLocale::ZhHans, false) => {
                format!("插件 {name} 删除未完成（{reason}），部分数据可能已清除，请重试")
            }
            (iris_core::locale::UiLocale::En, true) => {
                format!("Could not remove {name} and retain its data ({reason}). Please retry.")
            }
            (iris_core::locale::UiLocale::En, false) => format!(
                "Removal of {name} was incomplete ({reason}). Some data may already be gone. Please retry."
            ),
        };
        out.push_toast(msg, true);
        out
    }

    fn handle_uninstalled_notice<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        plugin_id: String,
        now: Instant,
    ) -> PluginBatchOutcome {
        let name = self.display_name(&plugin_id);
        let mut out = self.cleanup_playback(ctx, Some(&plugin_id), None, now);
        self.cancel_pending_intents(Some(&plugin_id));
        self.clear_plugin_github_state(&plugin_id);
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
        out
    }

    fn handle_github_updated_notice(
        &mut self,
        installed: Installed,
        version: &str,
        manual: bool,
    ) -> PluginBatchOutcome {
        self.clear_plugin_github_state(&installed.plugin_id);
        let mut out = PluginBatchOutcome {
            status_changed: true,
            ..Default::default()
        };
        out.domain.theme_changed = true;
        out.domain.presets_changed = true;
        if manual {
            let name = self.display_name(&installed.plugin_id);
            let msg = match self.locale {
                iris_core::locale::UiLocale::ZhHans => format!("已将 {name} 更新至 v{version}"),
                iris_core::locale::UiLocale::En => format!("Updated {name} to v{version}"),
            };
            out.push_toast(msg, false);
        }
        out
    }

    fn handle_github_escalated_notice(
        &mut self,
        plugin_id: String,
        version: String,
        new_permissions: Vec<Capability>,
        network_changed: bool,
        prior_manifest_unavailable: bool,
    ) -> PluginBatchOutcome {
        let name = self.display_name(&plugin_id);
        self.record_github_escalated(plugin_id, version.clone(), new_permissions, network_changed);
        let mut out = PluginBatchOutcome {
            status_changed: true,
            ..Default::default()
        };
        let message = match (self.locale, prior_manifest_unavailable) {
            (iris_core::locale::UiLocale::ZhHans, true) => {
                format!("插件 {name} v{version}：无法确认已安装版本，需要人工确认")
            }
            (iris_core::locale::UiLocale::ZhHans, false) => {
                format!("插件 {name} 发现新版本 v{version}，需确认新增权限后升级")
            }
            (iris_core::locale::UiLocale::En, true) => format!(
                "Plugin {name} v{version}: could not verify prior version; manual confirmation required"
            ),
            (iris_core::locale::UiLocale::En, false) => {
                format!("Plugin {name} v{version} available; review new permissions to upgrade")
            }
        };
        out.push_toast(message, false);
        out
    }
}

pub(super) struct PlaybackNoticePayload {
    binding: Arc<Binding>,
    generation: Generation,
    ticket: Arc<RequestTicket>,
    playback: Playback,
    playlist: Vec<PlaylistEntry>,
    timeline: Option<Box<ResolvedTimelineMeta>>,
}

pub(super) struct AdmittedStreamMeta {
    pub(super) binding: Arc<Binding>,
    generation: Generation,
    uri: MediaUri,
    stream_variants: Vec<StreamVariant>,
    resolved_variant: Option<String>,
    playback_source_id: Option<String>,
    playback_entry_id: Option<String>,
    folder_id: Option<String>,
    details: Option<MediaDetails>,
    default_start: Option<PlaybackStart>,
    playlist_index: Option<u32>,
    pub(super) request: PendingResolveRequest,
    playlist: Vec<PlaylistEntry>,
    heat: Vec<HeatRange>,
    skip: Vec<SkipRange>,
}

impl AdmittedStreamMeta {
    fn is_current(&self, current: Generation) -> bool {
        self.binding.is_live()
            && self.generation.media == current.media
            && self.generation.context == current.context
    }
}

fn resolve_playback_ticket_target(
    target: &RequestTarget,
    pending: &PendingResolveRequest,
) -> Option<(MediaUri, bool)> {
    match target {
        RequestTarget::Resolve {
            source,
            entry,
            variant,
            next_media,
        } if *next_media == pending.intent.switching()
            && *source == pending.source_id
            && *entry == pending.entry_id
            && *variant == pending.variant =>
        {
            Some((
                MediaUri::Plugin {
                    plugin_id: pending.plugin_id.clone(),
                    source_id: pending.source_id.clone(),
                    entry_id: pending.entry_id.clone(),
                },
                false,
            ))
        }
        RequestTarget::Url { .. }
            if pending.source_id.is_empty() && pending.entry_id.is_empty() =>
        {
            Some((
                MediaUri::HttpUrl("https://plugin.invalid/private".into()),
                true,
            ))
        }
        _ => None,
    }
}

fn approved_stream_start(
    origin: &super::PlaybackOrigin,
    start: Option<PlaybackStart>,
    live: bool,
    provider_hint: Option<f64>,
    resume_enabled: bool,
    read_position: impl FnOnce() -> f64,
) -> Option<ScopedStart> {
    if let super::PlaybackOrigin::Switch { handoff, .. } = origin {
        let captured = (*handoff)?;
        return Some(ScopedStart {
            position: if live { 0. } else { captured.position },
            paused: captured.paused,
        });
    }
    let position = match start {
        Some(PlaybackStart::At { seconds }) if !live && ScopedStart::valid_position(seconds) => {
            seconds
        }
        Some(PlaybackStart::At { .. }) => return None,
        Some(PlaybackStart::Beginning) => 0.,
        _ if live || !resume_enabled => 0.,
        Some(PlaybackStart::Resume) => read_position(),
        None => {
            let stored = read_position();
            if stored > 0. {
                stored
            } else {
                provider_hint
                    .filter(|s| ScopedStart::valid_position(*s))
                    .unwrap_or_default()
            }
        }
    };
    Some(ScopedStart {
        position,
        paused: false,
    })
}

/// Exhaustive diff of all meaningful [`PlaybackSnapshot`] fields (skipping only high-frequency
/// `position` and `cache_duration`). Adding a field to `PlaybackSnapshot` fails compilation here
/// so both [`state_changed_meaningfully`] and [`snapshot_matches_live_state`] stay in sync.
macro_rules! diff_meaningful_snapshot {
    ($prev:expr, $next:expr; $($field:ident),+ $(,)?) => {{
        let PlaybackSnapshot {
            position: _,
            cache_duration: _,
            $($field),+
        } = $prev;
        $(*$field != $next.$field)||+
    }};
}

/// Compares `prev` against live playback + workspace state by reference without building a
/// [`PlaybackSnapshot`], skipping only `position` and `cache_duration` (matching
/// [`state_changed_meaningfully`]).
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

    // Cheap scalar checks first so mismatches bail before touching strings, tracks, or `Store`.
    if prev.media != expected_media
        || prev.kind != expected_kind
        || prev.duration != st.duration
        || prev.paused != st.paused
        || prev.volume != st.volume
        || prev.muted != st.muted
        || prev.speed != st.speed
        || prev.chapter != u32::try_from(st.current_chapter).ok()
        || prev.is_live != st.is_live
        || prev.buffering != st.buffering
        || prev.video_width != u32::try_from(st.video_size.0).ok().filter(|&v| v > 0)
        || prev.video_height != u32::try_from(st.video_size.1).ok().filter(|&v| v > 0)
        || prev.subs_visible != st.subs_visible
        || prev.sub_delay != st.sub_delay
        || prev.fullscreen != meta.fullscreen
        || prev.ab_start != st.ab_start
        || prev.ab_end != st.ab_end
        || prev.loop_file != st.loop_file
        || prev.rotation != st.rotation as i32
        || prev.hflip != st.hflip
        || prev.vflip != st.vflip
        || prev.audio_delay != st.audio_delay
        || prev.sub_pos != st.sub_pos
        || prev.secondary_subs_visible != st.secondary_subs_visible
        || prev.secondary_sub_track != st.secondary_sub.parse::<i64>().ok()
        || prev.ended != st.ended
        || prev.max_volume != st.max_volume
        || prev.video_fps != meta.video_fps
        || prev.always_on_top != meta.always_on_top
        || prev.sidebar_open != meta.sidebar_open
        || prev.queue_len != meta.queue_len
        || prev.queue_index != meta.queue_index
        || prev.tracks.len() != st.tracks.len()
        || prev.chapters.len() != st.chapters.len()
    {
        return false;
    }

    if prev.hwdec.as_deref() != (!st.hwdec.trim().is_empty()).then_some(st.hwdec.as_str())
        || prev.aspect.as_deref() != Some(aspect_wire_name(st.aspect))
        || prev.video_codec != meta.video_codec
        || prev.audio_codec != meta.audio_codec
        || prev.sidebar_mode.as_deref() != Some(sidebar_wire_name(meta.sidebar_mode))
        || prev.locale.as_deref() != (!meta.locale.is_empty()).then_some(meta.locale.as_str())
        || prev.theme_mode.as_deref()
            != (!meta.theme_mode.is_empty()).then_some(meta.theme_mode.as_str())
        || prev.queue_order.as_deref() != Some(queue_order_wire_name(meta.queue_order))
        || prev.on_eof.as_deref() != Some(meta.on_eof.wire_name())
    {
        return false;
    }

    let cur_uri = player.current_media_uri();
    let cur_fav = cur_uri.as_ref().is_some_and(|u| store.is_favorite(u));
    if prev.favorite != cur_fav {
        return false;
    }

    let identity = cur_uri
        .as_ref()
        .filter(|u| player.may_share_current_identity() && u.may_share_identity());
    match (prev.uri.as_ref(), identity) {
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
    if prev.title.as_deref() != expected_title.as_deref() {
        return false;
    }

    let hide_external_titles = identity.is_none();
    tracks_match_snapshot(&prev.tracks, hide_external_titles, &st.tracks)
        && chapters_match_snapshot(&prev.chapters, &st.chapters)
}

pub(super) fn tracks_match_snapshot(
    prev_tracks: &[TrackSummary],
    hide_external_titles: bool,
    live_tracks: &[Track],
) -> bool {
    if prev_tracks.len() != live_tracks.len() {
        return false;
    }
    for (pt, st_t) in prev_tracks.iter().zip(live_tracks.iter()) {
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
    true
}

pub(super) fn chapters_match_snapshot(
    prev_chapters: &[ApiChapter],
    live_chapters: &[Chapter],
) -> bool {
    if prev_chapters.len() != live_chapters.len() {
        return false;
    }
    for (pc, sc) in prev_chapters.iter().zip(live_chapters.iter()) {
        if pc.start_ms.0 != (sc.time.max(0.) * 1000.) as u64 || pc.title != sc.title {
            return false;
        }
    }
    true
}

pub(super) fn state_changed_meaningfully(prev: &PlaybackSnapshot, next: &PlaybackSnapshot) -> bool {
    diff_meaningful_snapshot!(
        prev,
        next;
        media, uri, title, kind, duration, paused, volume, muted, speed, favorite, chapter,
        is_live, buffering, tracks, video_width, video_height, hwdec, subs_visible, sub_delay,
        fullscreen, ab_start, ab_end, chapters, loop_file, on_eof, aspect, rotation, hflip,
        vflip, audio_delay, sub_pos, secondary_subs_visible, secondary_sub_track, ended,
        max_volume, video_fps, video_codec, audio_codec, always_on_top, sidebar_open,
        sidebar_mode, locale, theme_mode, queue_len, queue_index, queue_order
    )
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

pub(super) fn owned_queue_entries(
    sources: &[(&str, &str, &SourceDescriptor)],
    plugin_id: &str,
    items: Vec<PlaylistEntry>,
) -> Option<Vec<PlaylistEntry>> {
    for entry in &items {
        if !owns_media_source(sources, plugin_id, &entry.source_id)
            || entry
                .details
                .as_ref()
                .is_some_and(|d| d.unavailable_reason.is_some())
        {
            return None;
        }
    }
    Some(items)
}

pub(crate) fn queue_item_from_entry(plugin_id: &str, entry: &PlaylistEntry) -> QueueItem {
    let kind = match entry.kind {
        Some(SourceEntryKind::Audio) => Kind::Audio,
        Some(SourceEntryKind::Photo) => Kind::Photo,
        Some(SourceEntryKind::Video | SourceEntryKind::Live | SourceEntryKind::Folder) | None => {
            Kind::Video
        }
    };
    QueueItem::new(
        MediaUri::Plugin {
            plugin_id: plugin_id.to_owned(),
            source_id: entry.source_id.clone(),
            entry_id: entry.entry_id.clone(),
        },
        entry.title.clone(),
        kind,
    )
}

/// An untagged command never claims an arbitrary rule, even if the manifest
/// later adds or reorders rules controlling the same key.
fn resolve_automation_owner(
    plugin_id: &str,
    rules: &[iris_api::v2::AutoRuleSpec],
    key: ControlledStateKey,
    requested: Option<&str>,
) -> Option<AutomationOwner> {
    match requested {
        None => Some(AutomationOwner::plugin(plugin_id)),
        Some(id) => rules
            .iter()
            .any(|rule| {
                rule.id == id
                    && rule
                        .controls
                        .contains(&map_controlled_state_key_to_api(key))
            })
            .then(|| AutomationOwner::new(plugin_id, id)),
    }
}

impl PluginController {
    pub(crate) fn holds_automation_grant(
        &self,
        key: ControlledStateKey,
        owner: &AutomationOwner,
    ) -> bool {
        self.list().iter().any(|info| {
            info.id == owner.plugin_id
                && info.enabled
                && !info.runtime_auto_paused
                && matches!(
                    info.status,
                    iris_plugin_host::PluginStatus::Ready
                        | iris_plugin_host::PluginStatus::Loading
                        | iris_plugin_host::PluginStatus::Dormant
                )
                && info.installed.as_ref().is_some_and(|installed| {
                    installed.grants.contains(&Capability::ControlPlayback)
                        && owner.installation.as_deref().is_some_and(|(id, digest)| {
                            installed.installation_id == *id && installed.digest == *digest
                        })
                })
                && info.manifest.as_ref().is_some_and(|manifest| {
                    resolve_automation_owner(
                        &owner.plugin_id,
                        &manifest.auto_rules,
                        key,
                        owner.rule_id.as_deref(),
                    )
                    .is_some()
                })
        })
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

fn merge_media_details(
    resolved: Option<iris_api::v2::source::MediaDetails>,
    fallback: Option<iris_api::v2::source::MediaDetails>,
) -> Option<iris_api::v2::source::MediaDetails> {
    let Some(mut resolved) = resolved else {
        return fallback;
    };
    if let Some(fallback) = fallback {
        resolved.creator = resolved.creator.or(fallback.creator);
        resolved.collection = resolved.collection.or(fallback.collection);
        // A resolver may repeat the directory cover without repeating its snapshot.
        // Compare the whole resource, including grant and headers, not just the URL.
        if resolved.cover_revision.is_none()
            && (resolved.cover.is_none() || resolved.cover == fallback.cover)
        {
            resolved.cover_revision = fallback.cover_revision;
        }
        resolved.cover = resolved.cover.or(fallback.cover);
    }
    Some(resolved)
}

#[cfg(test)]
mod start_tests {
    use super::{PlaybackStart, ScopedStart, approved_stream_start};
    use crate::plugins::PlaybackOrigin;

    #[test]
    fn explicit_start_precedes_history_and_defaults_without_reading_history() {
        let origin = PlaybackOrigin::Standalone;
        let no_history = || panic!("history should not be read");
        for (start, expected) in [
            (PlaybackStart::Beginning, 0.),
            (PlaybackStart::At { seconds: 0. }, 0.),
            (PlaybackStart::At { seconds: 12.75 }, 12.75),
        ] {
            for enabled in [true, false] {
                assert_eq!(
                    approved_stream_start(
                        &origin,
                        Some(start),
                        false,
                        Some(44.),
                        enabled,
                        no_history
                    ),
                    Some(ScopedStart {
                        position: expected,
                        paused: false
                    })
                );
            }
        }
        for seconds in [-1., f64::INFINITY, f64::NAN, f64::MAX] {
            assert_eq!(
                approved_stream_start(
                    &origin,
                    Some(PlaybackStart::At { seconds }),
                    false,
                    None,
                    true,
                    no_history
                ),
                None
            );
        }
        assert_eq!(
            approved_stream_start(
                &origin,
                Some(PlaybackStart::At { seconds: 0. }),
                true,
                None,
                true,
                no_history
            ),
            None
        );
    }

    #[test]
    fn resume_respects_settings_and_only_unspecified_start_uses_provider_hint() {
        for (start, enabled, stored, expected) in [
            (None, true, 4., 4.),
            (None, true, 0., 12.),
            (None, false, 4., 0.),
            (Some(PlaybackStart::Resume), true, 4., 4.),
            (Some(PlaybackStart::Resume), false, 4., 0.),
            (Some(PlaybackStart::Resume), true, 0., 0.),
        ] {
            let actual = approved_stream_start(
                &PlaybackOrigin::Standalone,
                start,
                false,
                Some(12.),
                enabled,
                || {
                    assert!(enabled);
                    stored
                },
            );
            assert_eq!(actual.unwrap().position, expected);
        }
        let captured = ScopedStart {
            position: 0.125,
            paused: true,
        };
        let change = PlaybackOrigin::Switch {
            previous: None,
            handoff: Some(captured),
        };
        for live in [false, true] {
            let result = approved_stream_start(
                &change,
                Some(PlaybackStart::Beginning),
                live,
                None,
                false,
                || panic!(),
            );
            assert_eq!(
                result,
                Some(ScopedStart {
                    position: if live { 0. } else { captured.position },
                    paused: true
                })
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_core::ownership::SessionOwnership;

    #[test]
    fn cover_revision_only_follows_the_same_resource_and_grant() {
        use iris_api::v2::{source::MediaDetails, stream::RemoteResource};

        let cover = RemoteResource {
            url: "https://example.test/album".into(),
            headers: Vec::new(),
            origin_grant: Some(iris_api::v2::Id(1)),
        };
        let revision = |resource, explicit: Option<&str>| {
            let details = |cover, revision: Option<&str>| MediaDetails {
                cover,
                cover_revision: revision.map(str::to_owned),
                ..Default::default()
            };
            merge_media_details(
                Some(details(resource, explicit)),
                Some(details(Some(cover.clone()), Some("album-1"))),
            )
            .unwrap()
            .cover_revision
        };
        assert_eq!(revision(None, None).as_deref(), Some("album-1"));
        assert_eq!(
            revision(Some(cover.clone()), None).as_deref(),
            Some("album-1")
        );
        assert_eq!(
            revision(Some(cover.clone()), Some("new")).as_deref(),
            Some("new")
        );
        for changed in [
            RemoteResource {
                url: "https://example.test/track".into(),
                ..cover.clone()
            },
            RemoteResource {
                headers: vec![("Accept".into(), "image/png".into())],
                ..cover.clone()
            },
            RemoteResource {
                origin_grant: Some(iris_api::v2::Id(2)),
                ..cover.clone()
            },
        ] {
            assert_eq!(revision(Some(changed), None), None);
        }
    }

    #[test]
    fn automation_identity_uses_the_declared_rule_not_manifest_order() {
        let mut rules: Vec<iris_api::v2::AutoRuleSpec> = serde_json::from_value(serde_json::json!([
            {"id":"study","title":"Study","controls":["playback_speed"]},
            {"id":"podcast","title":"Podcast","controls":["playback_speed"],"default_enabled":true},
            {"id":"aspect","title":"Aspect","controls":["aspect_ratio"]}
        ])).unwrap();
        let key = ControlledStateKey::PlaybackSpeed;
        for _ in 0..2 {
            let resolve = |id| resolve_automation_owner("demo", &rules, key, id);
            assert_eq!(resolve(None), Some(AutomationOwner::plugin("demo")));
            assert_ne!(resolve(None), Some(AutomationOwner::new("demo", "default")));
            assert!(resolve(Some("missing")).is_none());
            assert!(resolve(Some("aspect")).is_none());
            let mut owners = SessionOwnership::new();
            assert!(
                owners
                    .request_automation(key, resolve(Some("study")).unwrap())
                    .is_applied()
            );
            assert_eq!(
                owners.request_automation(key, resolve(Some("podcast")).unwrap()),
                AutomationOutcome::ConflictPending {
                    active_owner: AutomationOwner::new("demo", "study"),
                    challenger: AutomationOwner::new("demo", "podcast")
                }
            );
            rules.reverse();
        }
    }
}
