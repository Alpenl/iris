use super::{
    Binding, Command, Commands, Notice, SourceError,
    jobs::{Work, guarded},
    review_slots::ReviewPhase,
    worker::{FaultState, PendingSend, PendingUninstall, Plugin, Window, Worker},
};
use crate::actor::{Status, Update};
use crate::diagnostics::DiagnosticSource;
use crate::installation::UpdateCommitState;
use crate::instance::Blob;
use crate::ledger::Resource;
use crate::requests::RequestTicket;
use crate::scope::{EventRequest, event_scope};
use crate::subtitle_transfer::{
    ExecutedSubtitleTransfer, ScopedTransferRequest, SubtitleBindingContext,
    execute_scoped_transfer_http,
};
use iris_api::v2::{Capability, ErrorCode, Generation, HostCommand, HostEvent, Id, Role};
use std::{collections::BTreeSet, sync::Arc};

struct WindowSend {
    queue_revision: u64,
    window: Id,
    event: Arc<HostEvent<serde_json::Value>>,
    generation: Generation,
    request: Option<Arc<RequestTicket>>,
    origin: crate::hub::EventOrigin,
    wake_if_dormant: bool,
    attachment: Option<(Id, Arc<Blob>)>,
}

pub(super) struct AttachedSend<'a> {
    pub queue_revision: u64,
    pub window: Id,
    pub event: HostEvent<serde_json::Value>,
    pub generation: Generation,
    pub request: Option<&'a Arc<RequestTicket>>,
    pub origin: crate::hub::EventOrigin,
    pub attachment: Option<(Id, Arc<Blob>)>,
}

struct SubtitleTransferCommand<'a> {
    request_id: Id,
    transfer_id: Id,
    endpoint: &'a str,
    content_type: Option<&'a str>,
    headers: &'a [(String, String)],
    payload_blob: Id,
}

impl Worker {
    pub(crate) fn command(&mut self, command: Command) {
        if self.shutdown {
            return;
        }
        match command {
            Command::Snapshot {
                window,
                generation,
                snapshot,
            } => {
                if let Some(window) = self.active_window_mut(window)
                    && generation == window.generation
                {
                    window.snapshot = Some(*snapshot);
                }
            }
            Command::SyncChapters {
                window,
                generation,
                duration,
                chapters,
            } => {
                if let Some(window) = self.active_window_mut(window)
                    && crate::scope::EventScope::MediaScoped.matches(generation, window.generation)
                {
                    let snap = window
                        .snapshot
                        .get_or_insert_with(iris_api::v2::source::PlaybackSnapshot::default);
                    snap.duration = duration;
                    snap.chapters = chapters;
                }
            }
            Command::Open(inbox) => {
                let (closed, generation) = {
                    let state = inbox.lock();
                    (state.closed, state.generation)
                };
                if closed || self.windows.len() >= crate::MAX_PLUGIN_WINDOWS {
                    return;
                }
                let id = inbox.id;
                self.windows.insert(
                    id,
                    Window {
                        inbox,
                        snapshot: None,
                        generation,
                    },
                );
                self.dirty = true;
            }
            Command::Advance { window, generation } => {
                let (old_generation, subtitle_session, inbox) = {
                    let Some(state) = self.active_window_mut(window) else {
                        return;
                    };
                    let old_generation = state.generation;
                    state.generation = generation;
                    if generation.media != old_generation.media {
                        state.snapshot = None;
                    }
                    let inbox = state.inbox.clone();
                    let subtitle_session = {
                        let mut inbox_state = inbox.lock();
                        if generation.media != old_generation.media {
                            inbox_state.subtitle.media_id = generation.media;
                        }
                        inbox_state.subtitle.session_id
                    };
                    (old_generation, subtitle_session, inbox)
                };
                if generation.media != old_generation.media {
                    self.shared
                        .subtitle_transfers
                        .on_media_changed(subtitle_session, generation.media);
                }
                let mut failed = Vec::new();
                let mut refreshed_access = Vec::new();
                for (id, plugin) in &mut self.plugins {
                    let has_failure = plugin.fault.failure_code().is_some();
                    if plugin.windows.attached.contains(&window)
                        && let Some(running) = plugin.running_mut()
                    {
                        if generation.media != old_generation.media {
                            running.standby.mark_missed_snapshot(window);
                        }
                        if has_failure {
                            if generation.media != old_generation.media {
                                let _ = running.control.close_window(window);
                                plugin.windows.attached.remove(&window);
                            }
                            continue;
                        }
                        match running
                            .control
                            .advance_window(window, generation)
                            .and_then(|_| running.control.window_access(window))
                        {
                            Ok(access) => refreshed_access.push(access),
                            Err(error) => failed.push((id.clone(), error)),
                        }
                    }
                }
                if !refreshed_access.is_empty() {
                    let mut inbox_state = inbox.lock();
                    if !inbox_state.closed {
                        for access in refreshed_access {
                            inbox_state.access.insert(access.owner.clone(), access);
                        }
                    }
                }
                for (id, error) in failed {
                    self.fail_plugin(&id, error);
                }
                if let Some(state) = self.active_window(window) {
                    state.inbox.notify();
                }
            }
            Command::Send {
                queue_revision,
                window,
                plugin,
                event,
                generation,
                request,
                origin,
                wake_if_dormant,
                attachment,
            } => {
                let submission = origin.modal_submission();
                let result = self.send(
                    &plugin,
                    WindowSend {
                        queue_revision,
                        window,
                        event,
                        generation,
                        request,
                        origin,
                        wake_if_dormant,
                        attachment,
                    },
                );
                if let Err((error, req_back)) = result {
                    // Stale/cancelled non-request events (e.g. a Tick or StateChanged
                    // racing with Advance) are expected and should not toast errors.
                    self.fail_pending_request(window, &plugin, req_back, submission, error, true);
                }
            }
            Command::Activate {
                window,
                plugin,
                hold_ui,
            } => {
                if !self.windows.contains_key(&window) {
                    return;
                }
                let check = match self.plugins.get_mut(&plugin) {
                    Some(state) if state.enabled && !state.is_uninstalling() => {
                        state.check_fault_and_clear_retryable(true).map(|()| {
                            state.windows.want.insert(window);
                            if hold_ui {
                                state.windows.ui.insert(window);
                            }
                        })
                    }
                    _ => Err(ErrorCode::StaleHandle),
                };
                if let Err(err) = check {
                    self.error(window, Some(plugin), None, err, None);
                    return;
                }
                self.leave_standby_and_replay(&plugin);
                self.dirty = true;
            }
            Command::ReleaseUi { window, plugin } => {
                if let Some(state) = self.plugins.get_mut(&plugin) {
                    state.windows.ui.remove(&window);
                    self.dirty = true;
                }
            }
            Command::RetrySuspended { window, plugin } => {
                if !self.windows.contains_key(&window) {
                    return;
                }
                let telemetry = self.config.runtime.resources.telemetry.clone();
                let precheck = {
                    let Some(state) = self.plugins.get(&plugin) else {
                        self.error(window, Some(plugin), None, ErrorCode::StaleHandle, None);
                        return;
                    };
                    if !state.enabled || state.is_uninstalling() {
                        self.error(window, Some(plugin), None, ErrorCode::StaleHandle, None);
                        return;
                    }
                    if !state.fault.is_suspended() && !state.fault.is_runtime_auto_paused() {
                        self.error(window, Some(plugin), None, ErrorCode::BadState, None);
                        return;
                    }
                    (
                        state.record.as_ref().ok().cloned(),
                        state.manifest.as_ref().map(|m| m.version.clone()),
                        state.fault.is_suspended(),
                    )
                };
                if let (Some(rec), ver, true) = precheck {
                    match self
                        .config
                        .installer
                        .prepare_manual_retry(&rec, ver.as_deref())
                    {
                        Ok(current) => {
                            if let Some(state) = self.plugins.get_mut(&plugin) {
                                state.record = Ok(current);
                            }
                        }
                        Err(err) => {
                            log::warn!(
                                "manual retry failed for `{plugin}` ({err:?}); staying suspended"
                            );
                            self.error(window, Some(plugin), None, err, None);
                            return;
                        }
                    }
                }
                self.scan_state.invalidate_running();
                let pending_sends = if let Some(state) = self.plugins.get_mut(&plugin) {
                    let pending = std::mem::take(&mut state.windows.pending_sends);
                    state.stop_and_retire(&telemetry, &mut self.retiring);
                    state.fault = FaultState::Clear;
                    state.windows.want.insert(window);
                    state.windows.ui.insert(window);
                    pending
                } else {
                    std::collections::VecDeque::new()
                };
                for send in pending_sends {
                    self.fail_pending_request(
                        send.window,
                        &plugin,
                        send.request,
                        send.origin.modal_submission(),
                        ErrorCode::Cancelled,
                        false,
                    );
                }
                self.dirty = true;
            }
            #[cfg(test)]
            Command::SetStandbyTtl(ttl) => {
                self.standby_ttl = ttl;
            }
            Command::Enabled { plugin, enabled } => {
                if self.apply_plugin_enabled(&plugin, enabled) {
                    if enabled {
                        self.config.disabled.remove(&plugin);
                    } else {
                        self.config.disabled.insert(plugin);
                    }
                }
            }
            Command::Uninstall {
                window,
                plugin,
                installation_id,
                keep_data,
            } => {
                if self.config.installer.is_bundled(&plugin) {
                    self.error(window, Some(plugin), None, ErrorCode::Denied, None);
                    return;
                }
                if self.is_uninstalling(&plugin) {
                    self.error(window, Some(plugin), None, ErrorCode::Backpressure, None);
                    return;
                }
                let Some(record) = self
                    .plugins
                    .get(&plugin)
                    .and_then(|p| p.record.as_ref().ok())
                    .filter(|r| r.installation_id == installation_id)
                    .cloned()
                else {
                    self.error(window, Some(plugin), None, ErrorCode::StaleHandle, None);
                    return;
                };
                self.cancel_upgrade_jobs(&plugin);
                let telemetry = self.config.runtime.resources.telemetry.clone();
                let Some(state) = self.plugins.get_mut(&plugin) else {
                    self.error(window, Some(plugin), None, ErrorCode::StaleHandle, None);
                    return;
                };
                state.stop_with_telemetry(&telemetry);
                state.restart = false;
                state.uninstalling = Some(PendingUninstall {
                    window,
                    keep_data,
                    record: Some(record.clone()),
                });
                self.revoke_installation_resources(&plugin, &record.installation_id, true);
                self.dirty = true;
            }
            Command::Reload { disabled } => {
                if let Some(disabled) = disabled {
                    self.config.disabled = disabled;
                }
                let telemetry = self.config.runtime.resources.telemetry.clone();
                let mut stopped_targets = Vec::new();
                for (id, plugin) in &mut self.plugins {
                    if plugin.is_uninstalling() {
                        continue;
                    }
                    let enabled = !self.config.disabled.contains(id);
                    plugin.enabled = enabled;
                    plugin.stop_with_telemetry(&telemetry);
                    plugin.restart = enabled && plugin.is_declarative();
                    if !enabled {
                        plugin.fault.clear_non_suspended();
                    }
                    if let Ok(rec) = &plugin.record {
                        stopped_targets.push((id.clone(), rec.installation_id.clone()));
                    }
                }
                for (id, inst_id) in stopped_targets {
                    self.revoke_installation_resources(&id, &inst_id, false);
                }
                self.scan_state.request_rescan();
                self.dirty = true;
            }
            Command::SyncDisabled { disabled } => {
                self.config.disabled = disabled;
                let ids: Vec<String> = self.plugins.keys().cloned().collect();
                for id in ids {
                    let enabled = !self.config.disabled.contains(&id);
                    if self.plugins.get(&id).is_some_and(|p| p.enabled != enabled) {
                        self.apply_plugin_enabled(&id, enabled);
                    }
                }
            }
            Command::Review { window, id, path } => {
                if let Err(error) = self.review(window, id, path) {
                    self.error(window, None, Some(id), error, None);
                }
            }
            Command::ReviewGithub {
                window,
                id,
                bytes,
                github,
            } => {
                if let Err(error) = self.review_github(window, id, bytes, github) {
                    self.error(window, None, Some(id), error, None);
                }
            }
            Command::ApplyGithubUpdate {
                window,
                bytes,
                github,
                manual,
            } => {
                if let Err(error) = self.submit_github_upgrade(window, bytes, github, manual) {
                    log::warn!("GitHub update submission failed: {error:?}");
                    self.error(window, None, None, error, None);
                }
            }
            Command::SetGithubPolicy {
                window,
                plugin,
                auto_update,
                unpin,
            } => {
                if let Err(error) =
                    self.submit_github_policy(window, plugin.clone(), auto_update, unpin)
                {
                    self.error(window, Some(plugin), None, error, None);
                }
            }
            Command::Approve {
                window,
                id,
                grants,
                keep_identity,
            } => {
                let result = self.approve(window, id, grants, keep_identity);
                if let Err(error) = result {
                    self.error(window, None, Some(id), error, None);
                }
            }
            Command::DismissReview { window, id } => {
                if let Some(slot) = self.reviews.dismiss(id, window) {
                    slot.meta.cancel.cancel();
                }
            }
            Command::ConfirmOrigin {
                window,
                id,
                allow,
                insecure_auth,
            } => {
                if let Err(error) = self.confirm_origin(window, id, allow, insecure_auth) {
                    self.error(window, None, Some(id), error, None);
                }
            }
            Command::DevReview { window, id, path } => {
                if let Err(error) = self.review_dev_path(window, id, path) {
                    self.error(window, None, Some(id), error, None);
                }
            }
            Command::DevReload {
                window,
                plugin,
                path,
            } => {
                if let Err(error) = self.submit_dev_reload(window, plugin.clone(), path) {
                    self.error(window, Some(plugin), None, error, None);
                }
            }
        }
    }

    fn apply_plugin_enabled(&mut self, plugin: &str, enabled: bool) -> bool {
        let telemetry = self.config.runtime.resources.telemetry.clone();
        let mut disabled_target = None;
        let mut enabled_asset = None;
        let Some(state) = self.plugins.get_mut(plugin) else {
            return false;
        };
        if state.is_uninstalling() {
            return false;
        }
        state.enabled = enabled;
        if enabled {
            state.fault.clear_non_suspended();
            state.restart = state.is_declarative();
            if state.manifest.is_some()
                && let Ok(rec) = &state.record
            {
                enabled_asset = Some((rec.installation_id.clone(), rec.digest));
            }
        } else {
            disabled_target = state
                .record
                .as_ref()
                .ok()
                .map(|r| (plugin.to_owned(), r.installation_id.clone()));
            state.restart = false;
            state.stop_with_telemetry(&telemetry);
        }
        self.dirty = true;
        if let Some((inst_id, digest)) = enabled_asset {
            self.shared.assets.allow_version(&inst_id, digest);
        }
        if let Some((plugin_id, inst_id)) = disabled_target {
            self.revoke_installation_resources(&plugin_id, &inst_id, false);
        }
        true
    }

    fn send(
        &mut self,
        plugin: &str,
        send: WindowSend,
    ) -> Result<(), (ErrorCode, Option<Arc<RequestTicket>>)> {
        let WindowSend {
            queue_revision,
            window,
            event,
            generation,
            request,
            origin,
            wake_if_dormant,
            attachment,
        } = send;
        #[cfg(test)]
        if let crate::hub::EventOrigin::Component(t) = &origin {
            t.checkpoint(crate::actor::component::Checkpoint::Dispatch, window);
        }
        if request.as_ref().is_some_and(|r| r.cancel.is_cancelled())
            || matches!(&origin,crate::hub::EventOrigin::Component(t) if !t.eligible())
            || matches!(&origin,crate::hub::EventOrigin::Bound{request_scope,..} if request_scope.is_cancelled())
        {
            return Err((ErrorCode::Cancelled, request));
        }
        let scope = event_scope(&event);
        let state = match self.active_window_mut(window) {
            Some(w) => w,
            None => return Err((ErrorCode::StaleHandle, request)),
        };
        let (closed, inbox_gen, media_trigger) = {
            let s = state.inbox.lock();
            let trigger = match event.as_ref() {
                HostEvent::MediaOpened { snapshot, .. } if wake_if_dormant => {
                    let Some(grant) = s
                        .media_triggers
                        .get(plugin)
                        .filter(|g| Some(g.kind) == snapshot.kind)
                    else {
                        return Err((ErrorCode::Denied, request));
                    };
                    Some(grant.clone())
                }
                _ => None,
            };
            (s.closed, s.generation, trigger)
        };
        let gen_ok = scope.matches(generation, state.generation)
            && scope.matches(generation, inbox_gen)
            && !crate::scope::event_generation_stale(&event, inbox_gen);
        if closed || !gen_ok {
            return Err((ErrorCode::StaleHandle, request));
        }
        match event.as_ref() {
            // Full snapshots are stored once per broadcast. Individual deliveries
            // may be filtered, stale or targeted to a single plugin.
            HostEvent::Seeked { position, .. } => {
                if let Some(snapshot) = state.snapshot.as_mut() {
                    snapshot.position = *position;
                }
            }
            HostEvent::Tick {
                position,
                duration,
                paused,
                ..
            } => {
                if let Some(snapshot) = state.snapshot.as_mut() {
                    snapshot.position = *position;
                    snapshot.duration = *duration;
                    snapshot.paused = *paused;
                }
            }
            _ => {}
        }
        // Observe idleness BEFORE queueing passive work. If the last callback
        // finished between two ticks, sampling only after dispatch can see a
        // busy mailbox forever. Keep the same lease and pending-work checks as
        // the normal poll, and never evict in front of a foreground request.
        let end_use = matches!(
            event.as_ref(),
            HostEvent::ComponentUse {
                change: iris_api::v2::ComponentChange::End,
                ..
            }
        );
        if !wake_if_dormant
            && !end_use
            && self.plugins.get(plugin).is_some_and(|entry| {
                entry.init_confirmed()
                    && entry.standby_since().is_none()
                    && entry.windows.ui.is_empty()
                    && entry.windows.attached.contains(&window)
                    && entry.control().is_some_and(|c| c.status() == Status::Ready)
            })
        {
            self.evaluate_standby(plugin);
        }
        let Some(entry) = self.plugins.get_mut(plugin) else {
            return Err((ErrorCode::StaleHandle, request));
        };
        if entry.is_uninstalling()
            || !origin.accepts_installation(entry.record.as_ref().ok())
            || !origin.accepts_binding(entry.binding())
            || media_trigger
                .as_ref()
                .is_some_and(|grant| !entry.record.as_ref().is_ok_and(|i| grant.matches(i)))
        {
            return Err((ErrorCode::StaleHandle, request));
        }
        if let Err(error) = entry.check_fault_and_clear_retryable(wake_if_dormant) {
            return Err((error, request));
        }
        if !entry.enabled {
            return Err((ErrorCode::Backpressure, request));
        }
        let is_ready_attached = entry.init_confirmed()
            && entry.windows.attached.contains(&window)
            && (!wake_if_dormant || entry.windows.pending_sends.is_empty())
            && entry.control().is_some_and(|c| {
                c.status() == Status::Ready
                    && !Self::is_waiting_for_source(c, &event, request.as_ref())
            });
        if is_ready_attached {
            let is_standby = entry.running().is_some_and(|r| r.standby.is_standby());
            if is_standby && !end_use {
                if !wake_if_dormant {
                    // Never deliver passive broadcasts/ticks to a Standby plugin
                    // (otherwise `pending_actor_work` resets `standby_since` every tick).
                    if let Some(running) = entry.running_mut() {
                        running.standby.mark_missed_snapshot(window);
                    }
                    return Ok(());
                }
                self.leave_standby_and_replay(plugin);
            }
            return self
                .send_attached(
                    plugin,
                    AttachedSend {
                        queue_revision,
                        window,
                        event: Arc::unwrap_or_clone(event),
                        generation,
                        request: request.as_ref(),
                        origin,
                        attachment,
                    },
                )
                .map_err(|err| (err, request));
        }
        if !wake_if_dormant {
            // Ordinary broadcasts/ticks NEVER wake Dormant plugins or extend standby.
            return Ok(());
        }
        if entry.windows.pending_sends.len() >= 16 {
            return Err((ErrorCode::Backpressure, request));
        }
        entry.windows.want.insert(window);
        entry.windows.pending_sends.push_back(PendingSend {
            queue_revision,
            media_trigger,
            window,
            event: Arc::unwrap_or_clone(event),
            generation,
            request,
            origin,
            attachment,
        });
        self.leave_standby_and_replay(plugin);
        self.dirty = true;
        Ok(())
    }

    pub(super) fn send_attached(
        &mut self,
        plugin: &str,
        send: AttachedSend<'_>,
    ) -> Result<(), ErrorCode> {
        let AttachedSend {
            queue_revision,
            window,
            event,
            generation,
            request,
            origin,
            attachment,
        } = send;
        let state = self.active_window(window).ok_or(ErrorCode::StaleHandle)?;
        let scope = event_scope(&event);
        if !scope.matches(generation, state.generation) {
            return Err(ErrorCode::StaleHandle);
        }
        let current_generation = state.generation;
        let plugin_entry = self.plugins.get(plugin).ok_or(ErrorCode::StaleHandle)?;
        // A queued interaction can outlive the installation or control that
        // declared it, even when a replacement has the same public ID.
        if !origin.accepts_binding(plugin_entry.binding()) {
            return Err(ErrorCode::StaleHandle);
        }
        let control = plugin_entry.control().ok_or(ErrorCode::Backpressure)?;
        let (user_initiated, request_scope, mut preset) = match origin {
            crate::hub::EventOrigin::Interaction {
                submission,
                user_initiated,
                ..
            } => {
                if !matches!(
                    (&event, &submission),
                    (HostEvent::ModalSubmit { .. }, Some(_))
                        | (HostEvent::SourceEntryAction { .. }, None)
                ) {
                    return Err(ErrorCode::StaleHandle);
                }
                (
                    user_initiated,
                    submission.map(|submission| EventRequest::Modal {
                        submission,
                        cancel: None,
                    }),
                    None,
                )
            }
            crate::hub::EventOrigin::Component(turn) => {
                let installed = control.installed();
                if turn.session.owner != installed.installation_id
                    || turn.session.digest != installed.digest
                    || !turn.eligible()
                {
                    return Err(ErrorCode::StaleHandle);
                }
                return control.send_component(window, event, turn, queue_revision);
            }
            crate::hub::EventOrigin::Installed { user_initiated, .. } => {
                if !origin.accepts_installation(Some(control.installed())) {
                    return Err(ErrorCode::StaleHandle);
                }
                (user_initiated, None, None)
            }
            crate::hub::EventOrigin::Ordinary { user_initiated } => (user_initiated, None, None),
            crate::hub::EventOrigin::Bound {
                preset,
                installation,
                digest,
                request_scope,
            } => {
                if request_scope.is_cancelled()
                    || installation != control.installed().installation_id
                    || digest != control.installed().digest
                {
                    return Err(ErrorCode::StaleHandle);
                }
                (false, Some(request_scope), preset)
            }
        };
        if let HostEvent::WorkbenchRegionRequest { duration, .. } = &event
            && control
                .installed()
                .grants
                .contains(&Capability::ReadChapters)
        {
            let snap =
                state
                    .snapshot
                    .clone()
                    .unwrap_or_else(|| iris_api::v2::source::PlaybackSnapshot {
                        duration: *duration,
                        ..Default::default()
                    });
            let _ = control.send(
                window,
                HostEvent::StateChanged {
                    generation: current_generation,
                    snapshot: snap,
                },
            );
        }
        if let Some(request) = request {
            if request.owner != control.installed().installation_id || request.cancel.is_cancelled()
            {
                return Err(ErrorCode::StaleHandle);
            }
            control.send_with_blob(
                window,
                event,
                Some(EventRequest::Work(request.cancel.clone())),
                user_initiated,
                Some(queue_revision),
                attachment,
            )
        } else {
            control.send_with_blob(
                window,
                event,
                request_scope,
                user_initiated,
                Some(queue_revision),
                attachment,
            )?;
            if let Some(delivery) = &mut preset {
                delivery.admitted = true;
            }
            Ok(())
        }
    }

    fn approve(
        &mut self,
        window: Id,
        id: Id,
        grants: BTreeSet<Capability>,
        keep: bool,
    ) -> Result<(), ErrorCode> {
        let slot = self.reviews.get(&id).ok_or(ErrorCode::StaleHandle)?;
        if slot.window != window {
            return Err(ErrorCode::Denied);
        }
        if slot.expires.is_expired() || self.active_window(window).is_none() {
            return Err(ErrorCode::StaleHandle);
        }
        match &slot.phase {
            ReviewPhase::AwaitingConfirm(review)
                if !self.is_uninstalling(&review.manifest().id) => {}
            _ => return Err(ErrorCode::Backpressure),
        }
        let lease = self.reserve_job_lease()?;
        let (meta, review) = self
            .reviews
            .begin_applying(id)
            .ok_or(ErrorCode::StaleHandle)?;
        let dev_source = meta.dev_source.take();
        let mut installer = self.config.installer.clone();
        let setup = self.config.runtime.clone();
        let result = self.submit_reserved(false, "install", lease, move || Work::Installed {
            new_install: review.previous().is_none(),
            window,
            id,
            dev_source,
            result: guarded(|| {
                let installed =
                    review.approve_with_cleanup(&mut installer, grants, keep, |id| {
                        super::jobs::remove_installation_data(&setup, id)
                    })?;
                let meta = installer.read_package_meta(&installed, None);
                Ok((installed, meta))
            }),
        });
        if result.is_err() {
            self.reviews.remove(id);
        }
        result
    }

    pub(crate) fn cancellations(&mut self) {
        let mut failed = Vec::new();
        for (&window_id, window) in &self.windows {
            let (faults, all) = {
                let mut state = window.inbox.lock();
                (
                    std::mem::take(&mut state.faults),
                    std::mem::take(&mut state.cancelled),
                )
            };
            failed.extend(faults);
            for (plugin_id, ids) in all {
                let Some(plugin) = self.plugins.get(&plugin_id) else {
                    continue;
                };
                let Some(control) = plugin.control() else {
                    continue;
                };
                if !plugin.windows.attached.contains(&window_id) {
                    continue;
                }
                for id in ids {
                    let result = if id == Id(0) {
                        Err(ErrorCode::Backpressure)
                    } else {
                        control.send(window_id, HostEvent::RequestCancelled { request_id: id })
                    };
                    if let Err(error) = result {
                        failed.push((plugin_id.clone(), error));
                        break;
                    }
                }
            }
        }
        for (id, error) in failed {
            self.fail_plugin(&id, error);
        }
    }

    pub(crate) fn deliver(&mut self, plugin: &str, update: Update) {
        let Some(binding) = self
            .plugins
            .get(plugin)
            .and_then(Plugin::binding)
            .filter(|b| b.is_live())
            .cloned()
        else {
            return;
        };
        let origin_source = self.origin_source(&binding, &update);
        // Closing a browse can remove the ticket before the lookup above.
        // Discard that turn instead of treating it as an independent review.
        if update.is_cancelled() {
            return;
        }
        if update.commands.iter().any(|c| {
            !crate::validation::valid_panel_contract(
                c,
                &binding.manifest,
                &binding.installed.grants,
                update.window.is_some(),
            )
        }) {
            self.fail_plugin(plugin, ErrorCode::Denied);
            return;
        }
        if let Some(window) = update.window {
            let Some(current_gen) = self.active_window(window).map(|w| w.generation) else {
                return;
            };
            if update.generation.context != current_gen.context {
                return;
            }
            let update = Arc::new(update);
            let exact_gen = update.generation == current_gen;
            let mut indices = Vec::new();
            let api = binding
                .manifest
                .api_version
                .as_deref()
                .and_then(iris_api::ApiVersion::parse);
            let portrait_api = api.is_some_and(|v| v.supports(iris_api::PORTRAIT_PLAYBACK_API));
            let playback_api = api.is_some_and(|version| version.supports(iris_api::PLAYBACK_API));
            for (index, command) in update.commands.iter().enumerate() {
                let source_cancel = origin_source.as_ref().and_then(|(id, cancel)| {
                    matches!(command, HostCommand::RequestOrigin { request_id, .. } if request_id == id)
                        .then_some(cancel)
                });
                let receipt_scope = || {
                    source_cancel
                        .cloned()
                        .map(EventRequest::Receipt)
                        .or_else(|| update.modal_scope())
                };
                let result = match command {
                    HostCommand::PredecodeVideo {
                        preload_id,
                        gesture,
                        source,
                    } => {
                        if !portrait_api
                            || !binding.manifest.viewport_gestures.contains_key(gesture)
                        {
                            Err(ErrorCode::Unsupported)
                        } else if !exact_gen {
                            Err(ErrorCode::StaleHandle)
                        } else {
                            self.plugins
                                .get(plugin)
                                .and_then(Plugin::control)
                                .ok_or(ErrorCode::StaleHandle)
                                .and_then(|control| {
                                    control.playback_permit(window, update.generation, false)
                                })
                                .and_then(|permit| {
                                    permit.predecode(
                                        &self.preview_pool,
                                        update.clone(),
                                        *preload_id,
                                        *gesture,
                                        source.clone(),
                                    )
                                })
                        }
                    }
                    HostCommand::PreloadVideos { swipe_targets, .. }
                        if !portrait_api
                            || swipe_targets
                                .keys()
                                .any(|g| !binding.manifest.viewport_gestures.contains_key(g)) =>
                    {
                        Err(ErrorCode::Unsupported)
                    }
                    HostCommand::SetToolbar { buttons }
                        if !portrait_api && buttons.iter().any(|b| b.portrait_rail) =>
                    {
                        Err(ErrorCode::Unsupported)
                    }
                    HostCommand::SetPortraitWindow { .. } if !portrait_api => {
                        Err(ErrorCode::Unsupported)
                    }

                    _ if (matches!(
                        command,
                        HostCommand::CheckDependency { .. }
                            | HostCommand::DeliverText { .. }
                            | HostCommand::ResolveDelivery { .. }
                    ) || matches!(command, HostCommand::ProvideSourcePage {page,..} if !page.siblings.is_empty()))
                        && binding
                            .manifest
                            .api_version
                            .as_deref()
                            .and_then(iris_api::ApiVersion::parse)
                            .is_none_or(|v| !v.supports(iris_api::CATALOG_API)) =>
                    {
                        Err(ErrorCode::Unsupported)
                    }
                    HostCommand::SetTimelineMeta { activity, .. }
                        if !activity.is_empty()
                            && api.is_none_or(|v| {
                                !v.supports(iris_api::ApiVersion {
                                    major: 0,
                                    minor: 0,
                                    patch: 9,
                                })
                            }) =>
                    {
                        Err(ErrorCode::Unsupported)
                    }
                    _ if !playback_api && crate::validation::requires_playback_api(command) => {
                        Err(ErrorCode::Unsupported)
                    }
                    HostCommand::SetSources { .. } | HostCommand::Log { .. } => Ok(()), // shared catalog / host logging owns these commands
                    HostCommand::PublishSourceSummaries {
                        source_id, entries, ..
                    } => self.publish_source_summaries(plugin, &binding, source_id, entries),
                    HostCommand::ExecuteScopedSubtitleTransfer {
                        request_id,
                        transfer_id,
                        endpoint,
                        content_type,
                        headers,
                        payload_blob,
                    } => self.execute_subtitle_transfer(
                        window,
                        plugin,
                        binding.clone(),
                        &update,
                        SubtitleTransferCommand {
                            request_id: *request_id,
                            transfer_id: *transfer_id,
                            endpoint,
                            content_type: content_type.as_deref(),
                            headers,
                            payload_blob: *payload_blob,
                        },
                    ),
                    command
                        if crate::scope::media_update(command)
                            || matches!(command, HostCommand::SetWorkbenchRegion { .. }) =>
                    {
                        if update.generation.media == current_gen.media {
                            indices.push(index);
                        }
                        Ok(())
                    }
                    HostCommand::RequestOrigin { request_id, origin } => {
                        if source_cancel.is_some_and(|cancel| cancel.is_cancelled()) {
                            continue;
                        }
                        self.request_origin(
                            window,
                            binding.clone(),
                            update.generation,
                            *request_id,
                            origin,
                            receipt_scope(),
                        )
                    }
                    HostCommand::ProvideSourcePage { request_id, page } => self.source_page(
                        window,
                        binding.clone(),
                        update.generation,
                        *request_id,
                        (**page).clone(),
                    ),
                    HostCommand::ResolveStream { request_id, media } => {
                        if !exact_gen {
                            Err(ErrorCode::StaleHandle)
                        } else {
                            self.playback(
                                window,
                                binding.clone(),
                                update.clone(),
                                *request_id,
                                media,
                            )
                        }
                    }
                    HostCommand::SourceError {
                        request_id,
                        message,
                        kind,
                        focus_field,
                    } => {
                        let Some(state) = self.active_window(window) else {
                            return;
                        };
                        let result = state.inbox.lock().requests.fail(
                            &binding.installed.installation_id,
                            *request_id,
                            update.generation.context,
                        );
                        if result.is_ok() {
                            self.config.runtime.resources.diagnostics.record_error(
                                plugin,
                                DiagnosticSource::HostError,
                                ErrorCode::IoError,
                                &format!(
                                    "Media source request #{} ({kind:?}): {message}",
                                    request_id.0
                                ),
                            );
                            self.source_error(
                                window,
                                plugin.into(),
                                *request_id,
                                SourceError {
                                    message: message.clone(),
                                    kind: *kind,
                                    focus_field: focus_field.clone(),
                                },
                            );
                        }
                        result
                    }
                    _ => {
                        if exact_gen || crate::scope::is_slot_command(command) {
                            indices.push(index);
                        }
                        Ok(())
                    }
                };
                if let Err(error) = result {
                    if matches!(
                        error,
                        ErrorCode::Denied | ErrorCode::InvalidArgument | ErrorCode::BadState
                    ) {
                        self.fail_plugin(plugin, error);
                        return;
                    }
                    let request = match command {
                        HostCommand::ProvideSourcePage { request_id, .. }
                        | HostCommand::ResolveStream { request_id, .. } => Some(*request_id),
                        _ => None,
                    };
                    // A changed page revision also returns StaleHandle. Retire only
                    // the matching live request and report its rejection immediately.
                    // A late or cancelled reply has no pending ticket to finish.
                    let failed_pending = request.is_some_and(|id| {
                        self.active_window(window).is_some_and(|win| {
                            win.inbox
                                .lock()
                                .requests
                                .fail(
                                    &binding.installed.installation_id,
                                    id,
                                    update.generation.context,
                                )
                                .is_ok()
                        })
                    });
                    if failed_pending
                        || !matches!(error, ErrorCode::StaleHandle | ErrorCode::Cancelled)
                    {
                        let request =
                            if let HostCommand::RequestOrigin { request_id, origin } = command {
                                let request = source_cancel.map(|_| *request_id);
                                let _ = self.reply_origin(
                                    window,
                                    &binding,
                                    *request_id,
                                    origin.clone(),
                                    receipt_scope(),
                                    None,
                                );
                                request
                            } else {
                                request
                            };
                        if request.is_none()
                            && let Some(owner) = update.modal_submission()
                        {
                            self.fail_pending_request(
                                window,
                                plugin,
                                None,
                                Some(owner.clone()),
                                error,
                                false,
                            );
                        } else {
                            self.error(window, Some(plugin.into()), request, error, None);
                        }
                    }
                }
            }
            if !indices.is_empty()
                && let Some(win) = self.active_window(window)
                && win.inbox.push(Notice::Commands(Commands {
                    binding,
                    update,
                    replay: false,
                    indices,
                })) == Err(ErrorCode::Backpressure)
            {
                self.fail_plugin(plugin, ErrorCode::Backpressure);
            }
            return;
        }

        // Global (`window == None`) update (e.g. from `Init`): retain a bounded replay copy
        // for late-joining windows and fan out to all currently open windows.
        let update = Arc::new(update);
        for cmd in &update.commands {
            if let HostCommand::PublishSourceSummaries {
                source_id, entries, ..
            } = cmd
                && let Err(err) =
                    self.publish_source_summaries(plugin, &binding, source_id, entries)
            {
                log::warn!("failed to persist source summaries for {plugin}: {err:?}");
            }
        }
        let indices: Vec<usize> = update
            .commands
            .iter()
            .enumerate()
            .filter_map(|(ix, cmd)| {
                (!matches!(
                    cmd,
                    HostCommand::SetSources { .. }
                        | HostCommand::PublishSourceSummaries { .. }
                        | HostCommand::Log { .. }
                ))
                .then_some(ix)
            })
            .collect();
        if indices.is_empty() {
            return;
        }
        let commands = Commands {
            binding,
            update,
            replay: false,
            indices,
        };
        if let Some(state) = self.plugins.get_mut(plugin) {
            if state.windows.global_updates.len() >= super::GLOBAL_REPLAY_LIMIT {
                state.windows.global_updates.remove(0);
            }
            state.windows.global_updates.push(Commands {
                replay: true,
                ..commands.clone()
            });
        }
        let attached_windows = self
            .plugins
            .get(plugin)
            .map(|state| state.windows.attached.clone())
            .unwrap_or_default();
        let mut backpressured = false;
        for win_id in attached_windows {
            if let Some(win) = self.windows.get(&win_id)
                && win.inbox.push(Notice::Commands(commands.clone()))
                    == Err(ErrorCode::Backpressure)
            {
                backpressured = true;
            }
        }
        if backpressured {
            self.fail_plugin(plugin, ErrorCode::Backpressure);
        }
    }

    fn source_page(
        &self,
        window: Id,
        binding: Arc<Binding>,
        generation: Generation,
        request: Id,
        page: iris_api::v2::source::SourcePage,
    ) -> Result<(), ErrorCode> {
        let inbox = &self
            .active_window(window)
            .ok_or(ErrorCode::StaleHandle)?
            .inbox;
        // The cursor advances exactly when its notice can be queued. Neither
        // window timeout nor backpressure can strand a committed cursor.
        let mut state = inbox.lock();
        if state.closed || generation.context != state.generation.context || !binding.is_live() {
            return Err(ErrorCode::StaleHandle);
        }
        let owner = &binding.installed.installation_id;
        if state.occupied() >= super::INBOX_NORMAL_LIMIT {
            state.requests.checked(owner, request, generation.context)?;
            return Err(ErrorCode::Backpressure);
        }
        let page = state
            .requests
            .accept_page(owner, request, generation.context, page)?;
        inbox.push_locked(
            state,
            Notice::Page {
                binding,
                generation,
                request,
                page: Arc::new(page),
            },
        )
    }

    fn playback(
        &self,
        window: Id,
        binding: Arc<Binding>,
        update: Arc<Update>,
        request: Id,
        media: &iris_api::v2::source::ResolvedMedia,
    ) -> Result<(), ErrorCode> {
        let inbox = self
            .active_window(window)
            .ok_or(ErrorCode::StaleHandle)?
            .inbox
            .clone();
        let owner = binding.installed.installation_id.clone();
        let ticket = inbox.lock().requests.take_playback(
            &owner,
            request,
            update.generation.context,
            media,
        )?;
        let next_media = match ticket.target {
            super::super::requests::RequestTarget::Resolve { next_media, .. } => next_media,
            super::super::requests::RequestTarget::Url { .. } => false,
            _ => return Err(ErrorCode::Denied),
        };
        let control = self
            .plugins
            .get(&binding.installed.plugin_id)
            .and_then(Plugin::control)
            .ok_or(ErrorCode::StaleHandle)?;
        let permit = control.playback_permit(window, update.generation, next_media)?;
        let memory = self.shared.ledger.reserve(
            &owner,
            &[(Resource::HostBytes, 2 << 20), (Resource::Task, 1)],
        )?;
        let media = media.clone();
        let shared = Arc::downgrade(&self.shared);
        self.config.runtime.resources.io.submit(
            Role::Stream,
            &owner,
            Box::new(move || {
                let result =
                    guarded(|| permit.prepare(&media.stream, &update.blobs, &ticket.cancel));
                let notice = result.map(|mut playback| {
                    playback.notice_lease = Some(memory);
                    playback.details = media.details.map(Box::new);
                    playback.default_start = media.default_start;
                    playback.playlist_index = media.playlist_index;
                    playback.chapters = media
                        .chapters
                        .iter()
                        .map(|c| iris_core::player::Chapter {
                            time: c.start_ms.0 as f64 / 1000.,
                            title: c.title.clone(),
                        })
                        .collect();
                    let timeline = if media.start_position_secs.is_some()
                        || !media.chapters.is_empty()
                        || !media.heat.is_empty()
                        || !media.skip.is_empty()
                    {
                        Some(Box::new(super::ResolvedTimelineMeta {
                            start_position_secs: media.start_position_secs,
                            chapters: media.chapters,
                            heat: media.heat,
                            skip: media.skip,
                        }))
                    } else {
                        None
                    };
                    Notice::Playback {
                        binding: binding.clone(),
                        generation: update.generation,
                        ticket: ticket.clone(),
                        playback,
                        playlist: media.playlist,
                        timeline,
                    }
                });
                if inbox.finish_playback(&binding, update.generation, &ticket, notice)
                    == Err(ErrorCode::Backpressure)
                {
                    inbox
                        .lock()
                        .faults
                        .insert(binding.installed.plugin_id.clone(), ErrorCode::Backpressure);
                    if let Some(shared) = shared.upgrade() {
                        shared.signal();
                    }
                }
            }),
        )
    }

    pub(super) fn publish_source_summaries(
        &mut self,
        plugin: &str,
        binding: &Binding,
        source_id: &str,
        entries: &[iris_api::v2::SourceEntrySummary],
    ) -> Result<(), ErrorCode> {
        if !binding.installed.grants.contains(&Capability::MediaSource) {
            return Err(ErrorCode::Denied);
        }
        // Never overwrite `previous_good`'s digest-pinned summary store on disk while
        // an update candidate is still awaiting first-use confirmation.
        let pending_first_use = self.plugins.get(plugin).is_some_and(|state| {
            state
                .record
                .as_ref()
                .ok()
                .is_some_and(|r| r.commit_state == UpdateCommitState::PendingFirstUse)
                || state.control().is_some_and(|c| {
                    c.installed().commit_state == UpdateCommitState::PendingFirstUse
                })
        });
        if pending_first_use {
            return Ok(());
        }
        let updated = self.summary_store.save_source(
            &binding.installed.installation_id,
            binding.installed.digest,
            source_id,
            entries.to_vec(),
        )?;
        if let Some(state) = self.plugins.get_mut(plugin) {
            state.source_summaries = updated;
            self.dirty = true;
        }
        Ok(())
    }

    fn execute_subtitle_transfer(
        &mut self,
        window: Id,
        plugin: &str,
        binding: Arc<Binding>,
        update: &Update,
        cmd: SubtitleTransferCommand<'_>,
    ) -> Result<(), ErrorCode> {
        let SubtitleTransferCommand {
            request_id,
            transfer_id,
            endpoint,
            content_type,
            headers,
            payload_blob,
        } = cmd;
        let Some(win) = self.active_window(window) else {
            return Ok(());
        };
        let Some(detached) = update.blobs.get(&payload_blob) else {
            self.send_transfer_error(
                window,
                plugin,
                request_id,
                transfer_id,
                ErrorCode::StaleHandle,
            );
            return Ok(());
        };
        let grant_track_wb = self.shared.subtitle_transfers.get_grant(request_id);
        let ctx = {
            let inbox_state = win.inbox.lock();
            let sub = &inbox_state.subtitle;
            SubtitleBindingContext::for_window_grant(
                grant_track_wb.as_ref(),
                sub.session_id,
                sub.media_id,
                inbox_state.generation.media,
                sub.track_id,
                &sub.track_revisions,
                &sub.alive_workbenches,
                binding.installed.installation_id.clone(),
                binding.installed.digest,
            )
        };
        let lease = match self.reserve_job_lease() {
            Ok(lease) => lease,
            Err(code) => {
                self.send_transfer_error(window, plugin, request_id, transfer_id, code);
                return Ok(());
            }
        };
        let diagnostics = self.config.runtime.resources.diagnostics.clone();
        let plan = match self.shared.subtitle_transfers.prepare_scoped_transfer(
            ScopedTransferRequest {
                plugin_id: plugin,
                request_id,
                transfer_id,
                endpoint,
                content_type,
                headers,
                payload_template: &detached.data.bytes,
            },
            &ctx,
            Some(&diagnostics),
        ) {
            Ok(plan) => plan,
            Err(code) => {
                self.send_transfer_error(window, plugin, request_id, transfer_id, code);
                return Ok(());
            }
        };
        let shared = self.shared.clone();
        let plugin_owned = plugin.to_owned();
        let owner = binding.installed.installation_id.clone();
        if let Err(code) = self.config.runtime.resources.io.submit(
            Role::Control,
            &owner,
            Box::new(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    execute_scoped_transfer_http(plan)
                }))
                .unwrap_or(ExecutedSubtitleTransfer {
                    request_id,
                    transfer_id,
                    status: None,
                    response_body: None,
                    error_code: Some(ErrorCode::Internal),
                    _memory: None,
                });
                let mut gate = shared.gate.lock().unwrap_or_else(|e| e.into_inner());
                gate.completed.push_back(super::jobs::Completed {
                    work: Work::SubtitleTransferDone {
                        window,
                        plugin: plugin_owned,
                        binding,
                        outcome,
                    },
                    _lease: lease,
                });
                gate.wake = true;
                shared.changed.notify_one();
            }),
        ) {
            self.shared
                .subtitle_transfers
                .release_unstarted_transfer(request_id, transfer_id);
            self.send_transfer_error(window, plugin, request_id, transfer_id, code);
            return Ok(());
        }
        self.shared
            .subtitle_transfers
            .clear_dispatched_source_text(request_id, transfer_id);
        self.jobs += 1;
        if let Some(state) = self.plugins.get_mut(plugin) {
            state.windows.in_flight_transfers = state.windows.in_flight_transfers.saturating_add(1);
        }
        Ok(())
    }

    fn send_transfer_error(
        &self,
        window: Id,
        plugin: &str,
        request_id: Id,
        transfer_id: Id,
        code: ErrorCode,
    ) {
        if let Some(control) = self.plugins.get(plugin).and_then(Plugin::control) {
            let _ = control.send(
                window,
                HostEvent::SubtitleTransferCompleted {
                    request_id,
                    transfer_id,
                    status: None,
                    response_blob: None,
                    error_code: Some(code as i32),
                    error_message: Some(format!("{code:?}")),
                },
            );
        }
    }
}
